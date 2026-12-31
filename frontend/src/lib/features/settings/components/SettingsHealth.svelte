<!--
	Settings > Health: what is wrong now, worst first, in a Status row that
	opens by itself; the setup checklist until its required steps are done;
	and Diagnostics, folded, which reads nothing until it is opened. Each
	problem is a chip, one sentence, how long and a Fix link; nothing wrong
	shows one torn card.
-->
<script lang="ts">
	import SettingsDiagnostics from './SettingsDiagnostics.svelte';
	import SettingsOnboardingChecklist from './SettingsOnboardingChecklist.svelte';
	import SettingsPageBar from './SettingsPageBar.svelte';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import SettingsRow from './SettingsRow.svelte';
	import SettingsValue from './SettingsValue.svelte';
	import { createSettingsPage } from './settingsPage.svelte';
	import { createSetupChecklist } from './setupChecklist.svelte';
	import {
		countBySeverity,
		getAdminProblemsQuery,
		problemKey,
		type ProblemSeverity,
		type ProblemsResponse
	} from '$lib/features/health/queries/problems.svelte';
	import { markProblemsSeen } from '$lib/features/health/state/problemAttention.svelte';
	import { describeProblem, howLong } from '$lib/features/health/components/problemText';
	import { withBasePath } from '$lib/utils/basePath';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import VinylRecord from '$lib/ui/VinylRecord.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import RecycleBinFolderAccept from '$lib/features/library-management/components/RecycleBinFolderAccept.svelte';

	const page = createSettingsPage('health', ['status']);
	const query = getAdminProblemsQuery({ refetchOnMount: 'always' });
	const checklist = createSetupChecklist();

	const SECTIONS: { severity: ProblemSeverity; title: string; chip: string }[] = [
		{ severity: 'broken', title: 'Needs you', chip: 'Broken' },
		{ severity: 'warning', title: 'Worth a look', chip: 'Warning' },
		{ severity: 'info', title: 'For your information', chip: 'Info' }
	];
	const TONES: Record<ProblemSeverity, 'error' | 'warning' | 'info'> = {
		broken: 'error',
		warning: 'warning',
		info: 'info'
	};

	function checkedAgo(checkedAt: number): string {
		const seconds = Math.max(0, Math.round((Date.now() - checkedAt) / 1000));
		return seconds < 90 ? `${seconds} s ago` : `${Math.round(seconds / 60)} min ago`;
	}

	const counts = $derived(query.data ? countBySeverity(query.data.problems) : null);
	const statusChip = $derived.by(() => {
		if (!counts) return query.isError ? ({ label: 'Not loaded', tone: 'error' } as const) : null;
		if (counts.broken > 0) return { label: 'Needs you', tone: 'error' } as const;
		if (counts.warning > 0) return { label: 'Worth a look', tone: 'warning' } as const;
		return { label: 'OK', tone: 'success' } as const;
	});
	const statusLine = $derived.by(() => {
		if (!counts) return '';
		const parts = [
			counts.broken > 0 ? `${counts.broken} ${counts.broken === 1 ? 'needs' : 'need'} you` : null,
			counts.warning > 0 ? `${counts.warning} worth a look` : null,
			counts.info > 0 ? `${counts.info} for your information` : null
		].filter(Boolean);
		return parts.length > 0 ? parts.join(', ') : 'Nothing is wrong';
	});

	$effect(() => {
		if (!query.data) return;
		markProblemsSeen(query.data.problems);
	});
</script>

<div class="flex flex-col gap-4">
	<SettingsPaneHeader page="health">
		{#snippet actions()}
			<Button variant="paper" size="sm" href={withBasePath('/settings/setup')}>Setup guide</Button>
		{/snippet}
	</SettingsPaneHeader>

	<div class="dn-set-rows">
		<SettingsRow block="status" chip={statusChip}>
			{#snippet value()}
				<SettingsValue
					loading={!query.data && !query.isError}
					failed={!query.data && query.isError}
					text={statusLine}
					quiet={query.data ? `checked ${checkedAgo(query.data.checked_at)}` : undefined}
				/>
			{/snippet}
			<div class="flex flex-col gap-4">
				<QueryBoundary
					{query}
					what="the health check"
					isEmpty={(data: ProblemsResponse) => data.problems.length === 0}
				>
					{#snippet empty()}
						<Card variant="torn" padding="lg">
							<div class="flex flex-col items-center gap-3 text-center">
								<VinylRecord sheen="acid" label class="h-28 w-28" />
								<p class="text-lg font-semibold text-title">Nothing is wrong.</p>
							</div>
						</Card>
					{/snippet}
					{#snippet children(data: ProblemsResponse)}
						{#each SECTIONS as section (section.severity)}
							{@const rows = data.problems.filter((p) => p.severity === section.severity)}
							{#if rows.length}
								<section class="border-t border-line pt-4 first:border-t-0 first:pt-0">
									<h4 class="dn-set-kicker mb-2">{section.title}</h4>
									<ul class="divide-y divide-line">
										{#each rows as problem (problemKey(problem))}
											{@const view = describeProblem(problem)}
											{@const since = howLong(problem.since_at, data.checked_at)}
											<li class="flex flex-wrap items-center gap-3 py-3">
												<StatusChip tone={TONES[problem.severity]}>{section.chip}</StatusChip>
												<div class="min-w-0 flex-1 basis-56">
													<div>
														{view.sentence}
														{#if problem.stale}<span class="text-sm text-muted">
																(last known)
															</span>{/if}
													</div>
													{#if view.detail}
														<p class="mt-0.5 break-words font-mono text-xs text-muted tabular-nums">
															{view.detail}
														</p>
													{/if}
												</div>
												{#if since}<span class="text-sm tabular-nums text-muted">{since}</span>{/if}
												{#if problem.accept_folder}
													<RecycleBinFolderAccept path={problem.accept_folder} />
												{/if}
												{#if view.fixHref}
													<Button variant="outline" size="xs" href={withBasePath(view.fixHref)}>
														Fix
													</Button>
												{/if}
											</li>
										{/each}
									</ul>
								</section>
							{/if}
						{/each}
					{/snippet}
				</QueryBoundary>
			</div>
		</SettingsRow>
		{#if !(checklist.ready && checklist.requiredDone)}
			<SettingsRow
				block="setup-checklist"
				chip={checklist.ready && checklist.next ? { label: 'Needs you', tone: 'warning' } : null}
			>
				{#snippet value()}
					<SettingsValue
						loading={!checklist.ready}
						text={checklist.next ? checklist.next.label : 'Done'}
						quiet={`${checklist.doneCount} of ${checklist.items.length}`}
					/>
				{/snippet}
				<SettingsOnboardingChecklist {checklist} />
			</SettingsRow>
		{/if}
		<SettingsRow block="diagnostics">
			{#snippet value()}
				<SettingsValue text="Provider calls, rate limits and background jobs" />
			{/snippet}
			<SettingsDiagnostics />
		</SettingsRow>
	</div>

	<SettingsPageBar {page} />
</div>
