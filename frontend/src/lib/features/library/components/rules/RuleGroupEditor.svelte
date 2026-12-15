<script lang="ts">
	import { Plus } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import RuleRow from './RuleRow.svelte';
	import {
		defaultRuleForField,
		MAX_RULES_PER_GROUP,
		validateTrackRule,
		type ArtistOption,
		type RuleDraftRow,
		type RuleEntity,
		type RuleMatch,
		type TrackRule
	} from '$lib/features/library/state/rules/types';

	interface Props {
		entity?: RuleEntity;
		match: RuleMatch;
		rows: RuleDraftRow[];
		minRules?: 0 | 1;
		artistCache?: Readonly<Record<string, ArtistOption>>;
		showErrors?: boolean;
		onartistresolved?: (artist: ArtistOption) => void;
	}

	let {
		entity = 'tracks',
		match = $bindable<RuleMatch>('all'),
		rows = $bindable<RuleDraftRow[]>([]),
		minRules = 0,
		artistCache = {},
		showErrors = false,
		onartistresolved
	}: Props = $props();

	let nextRowSeq = 0;

	const matchOptions: { value: RuleMatch; label: string }[] = [
		{ value: 'all', label: 'All rules' },
		{ value: 'any', label: 'Any rule' }
	];

	function addRule() {
		if (rows.length >= MAX_RULES_PER_GROUP) return;
		nextRowSeq += 1;
		rows = [
			...rows,
			{ id: `rule-${Date.now()}-${nextRowSeq}`, rule: defaultRuleForField('rating') }
		];
	}

	function updateRule(id: string, nextRule: TrackRule) {
		rows = rows.map((row) => (row.id === id ? { ...row, rule: nextRule } : row));
	}

	function removeRule(id: string) {
		if (rows.length <= minRules) return;
		rows = rows.filter((row) => row.id !== id);
	}

	const canRemove = $derived(rows.length > minRules);
	const removeLockedReason = $derived(
		minRules > 0 && rows.length <= minRules ? 'A smart playlist needs at least one rule.' : null
	);
	const atLimit = $derived(rows.length >= MAX_RULES_PER_GROUP);
</script>

<div class="space-y-3">
	<div class="flex flex-wrap items-center justify-between gap-2">
		<div class="flex flex-wrap items-center gap-2 max-sm:w-full">
			<span class="text-sm font-medium text-muted max-sm:sr-only">Match:</span>
			<div class="max-sm:w-full">
				<SegmentedChoice label="Match mode" size="sm" options={matchOptions} bind:value={match} />
			</div>
		</div>
		<span class="font-mono text-xs tabular-nums text-muted">
			{rows.length} / {MAX_RULES_PER_GROUP} rules
		</span>
	</div>

	{#if rows.length === 0}
		<div
			class="rounded-box border border-line bg-base-200 px-4 py-6 text-center text-sm text-muted"
		>
			No rules yet. Add a rule to narrow your {entity}.
		</div>
	{:else}
		<div class="space-y-2.5">
			{#each rows as row, index (row.id)}
				<RuleRow
					{row}
					{index}
					{entity}
					{canRemove}
					{removeLockedReason}
					{artistCache}
					error={showErrors ? validateTrackRule(row.rule) : null}
					onchange={(next) => updateRule(row.id, next)}
					{onartistresolved}
					onremove={() => removeRule(row.id)}
				/>
			{/each}
		</div>
	{/if}

	<div>
		<Button
			variant="outline"
			size="md"
			icon={Plus}
			locked={atLimit ? 'Up to 8 rules per filter' : null}
			class="max-sm:w-full"
			onclick={addRule}
		>
			Add rule
		</Button>
	</div>
</div>
