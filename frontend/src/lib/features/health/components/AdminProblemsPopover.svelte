<!--
	The admin's health mark: a loud red or amber button while a broken or
	warning problem is unseen, turning into a quiet Bell with a severity dot
	after the popover has been opened once. The popover lists the worst three
	problems with their severity, a New badge for unseen rows, a direct Fix
	link and a way to Settings > Health. The trigger is one Button so closing
	the panel returns focus to the same element without a layout jump.
-->
<script lang="ts">
	import { Bell, OctagonAlert, TriangleAlert } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import Popover from '$lib/ui/Popover.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { withBasePath } from '$lib/utils/basePath';
	import { describeProblem } from './problemText';
	import { problemKey, type Problem, type ProblemSeverity } from '../queries/problems.svelte';
	import {
		markProblemsSeen,
		seenProblemsChoice,
		summarizeProblemAttention
	} from '../state/problemAttention.svelte';

	interface Props {
		problems: Problem[];
		/** On a phone beside a Jam, keep the smaller 24px visual with a 44px hit area. */
		compact?: boolean;
	}

	let { problems, compact = false }: Props = $props();

	const SEVERITIES: Record<ProblemSeverity, { label: string; tone: 'error' | 'warning' | 'info' }> =
		{
			broken: { label: 'Needs you', tone: 'error' },
			warning: { label: 'Worth a look', tone: 'warning' },
			info: { label: 'Info', tone: 'info' }
		};

	const SMALL =
		'max-sm:relative max-sm:mx-1.5 max-sm:w-6 max-sm:px-0 max-sm:after:absolute max-sm:after:-inset-2.5';
	const LOUD_PHONE =
		'max-sm:relative max-sm:size-10 max-sm:min-h-0 max-sm:rounded-full max-sm:p-0 max-sm:after:absolute max-sm:after:-inset-1';
	const QUIET_BASE = 'relative size-10 min-h-0 p-0 [&>svg]:size-5';
	const QUIET_TOUCH = 'pointer-coarse:size-11';
	const QUIET_COMPACT = 'max-sm:mx-1.5 max-sm:size-6 max-sm:after:absolute max-sm:after:-inset-2.5';
	const QUIET_DOT_COMPACT = 'max-sm:-right-0.5 max-sm:-top-0.5 max-sm:h-2 max-sm:w-2';

	interface OpenSnapshot {
		loudSeverity: 'broken' | 'warning' | null;
		loudLabel: string;
		newKeys: string[];
	}

	let openSnapshot = $state.raw<OpenSnapshot | null>(null);

	const summary = $derived(summarizeProblemAttention(problems, seenProblemsChoice.value));
	const loud = $derived(
		openSnapshot ? openSnapshot.loudSeverity !== null : summary.loudSeverity !== null
	);
	const loudSeverity = $derived(openSnapshot ? openSnapshot.loudSeverity : summary.loudSeverity);
	const loudLabel = $derived(openSnapshot ? openSnapshot.loudLabel : summary.loudLabel);
	const label = $derived(loud ? loudLabel : summary.quietLabel);
	const dotClass = $derived(
		summary.dotSeverity === 'broken'
			? 'bg-error'
			: summary.dotSeverity === 'warning'
				? 'bg-warning'
				: 'bg-info'
	);
	const dotClasses = $derived(
		[
			'pointer-events-none absolute right-1.5 top-1.5 h-2.5 w-2.5 rounded-full ring-2 ring-base-100',
			compact ? QUIET_DOT_COMPACT : '',
			dotClass
		]
			.filter(Boolean)
			.join(' ')
	);
	const newKeys = $derived(new Set(openSnapshot?.newKeys ?? summary.newKeys));

	function onopen(): void {
		const current = summarizeProblemAttention(problems, seenProblemsChoice.value);
		openSnapshot = {
			loudSeverity: current.loudSeverity,
			loudLabel: current.loudLabel,
			newKeys: current.newKeys
		};
		markProblemsSeen(problems);
	}

	function onclose(): void {
		openSnapshot = null;
	}
</script>

<Popover {label} title="What is wrong" panelWidth={360} padding="none" {onopen} {onclose}>
	{#snippet trigger({ open, panelId, onclick })}
		<Button
			variant={loud ? (loudSeverity === 'broken' ? 'danger' : 'warning') : 'ghost'}
			size={loud ? 'xs' : 'md'}
			icon={loud ? (loudSeverity === 'broken' ? OctagonAlert : TriangleAlert) : Bell}
			pill={!loud}
			class={loud
				? compact
					? SMALL
					: LOUD_PHONE
				: `${QUIET_BASE} ${compact ? QUIET_COMPACT : QUIET_TOUCH}`}
			aria-label={label}
			title={label}
			aria-expanded={open}
			aria-haspopup="dialog"
			aria-controls={open ? panelId : undefined}
			{onclick}
		>
			{#if loud}
				<span class="max-sm:sr-only">{loudLabel}</span>
			{:else}
				<span class={dotClasses} aria-hidden="true"></span>
			{/if}
		</Button>
	{/snippet}
	{#snippet children(close)}
		<ul class="divide-y divide-line">
			{#each problems.slice(0, 3) as problem (problemKey(problem))}
				{@const key = problemKey(problem)}
				{@const view = describeProblem(problem)}
				{@const meta = SEVERITIES[problem.severity]}
				<li class="flex items-start gap-3 px-4 py-3">
					<div class="min-w-0 flex-1">
						<div class="flex flex-wrap items-center gap-2">
							<StatusChip size="xs" tone={meta.tone}>{meta.label}</StatusChip>
							{#if newKeys.has(key)}
								<span class="font-mono text-xs font-semibold uppercase tracking-wider text-primary">
									New
								</span>
							{/if}
						</div>
						<p class="mt-1 text-sm">{view.sentence}</p>
					</div>
					{#if view.fixHref}
						<Button
							variant="outline"
							size="xs"
							href={withBasePath(view.fixHref)}
							onclick={close}
							class="shrink-0 self-center pointer-coarse:min-h-11 pointer-coarse:min-w-11"
						>
							Fix
						</Button>
					{/if}
				</li>
			{/each}
		</ul>
		{#if problems.length > 3}
			<p class="border-t border-line px-4 py-2.5 text-xs text-muted">
				{problems.length - 3} more {problems.length - 3 === 1 ? 'problem' : 'problems'}
			</p>
		{/if}
		<div class="border-t border-line px-4 py-2.5">
			<Button
				variant="ghost"
				size="xs"
				href={settingsHref('status')}
				onclick={close}
				class="pointer-coarse:min-h-11"
			>
				See all problems
			</Button>
		</div>
	{/snippet}
</Popover>
