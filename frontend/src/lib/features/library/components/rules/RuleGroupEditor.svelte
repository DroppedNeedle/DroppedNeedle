<script lang="ts">
	import { Plus, X } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import RuleRow from './RuleRow.svelte';
	import {
		defaultRuleForField,
		maxRules,
		validateRule,
		type AnyRule,
		type ArtistOption,
		type RuleDraftGroup,
		type RuleDraftRow,
		type RuleEntity,
		type RuleMatch
	} from '$lib/features/library/state/rules/types';

	interface Props {
		entity?: RuleEntity;
		match?: RuleMatch;
		rows?: RuleDraftRow[];
		groups?: RuleDraftGroup[];
		minRules?: 0 | 1;
		artistCache?: Readonly<Record<string, ArtistOption>>;
		showErrors?: boolean;
		allowGroups?: boolean;
		allowExtendedTrackFields?: boolean;
		onartistresolved?: (artist: ArtistOption) => void;
	}

	let {
		entity = 'tracks',
		match = $bindable<RuleMatch>('all'),
		rows = $bindable<RuleDraftRow[]>([]),
		groups = $bindable<RuleDraftGroup[]>([]),
		minRules = 0,
		artistCache = {},
		showErrors = false,
		allowGroups = false,
		allowExtendedTrackFields = false,
		onartistresolved
	}: Props = $props();

	let nextRowSeq = 0;
	let nextGroupSeq = 0;

	const matchOptions: { value: RuleMatch; label: string }[] = [
		{ value: 'all', label: 'All rules' },
		{ value: 'any', label: 'Any rule' }
	];

	function makeRow(): RuleDraftRow {
		nextRowSeq += 1;
		return { id: `rule-${Date.now()}-${nextRowSeq}`, rule: defaultRuleForField('rating') };
	}

	const max = $derived(maxRules(entity));
	const leafTotal = $derived(
		rows.length + groups.reduce((total, group) => total + group.rows.length, 0)
	);
	const atLimit = $derived(leafTotal >= max);
	const limitReason = $derived(`Up to ${max} rules per filter`);

	function addRule() {
		if (atLimit) return;
		rows = [...rows, makeRow()];
	}

	function updateRule(id: string, nextRule: AnyRule) {
		rows = rows.map((row) => (row.id === id ? { ...row, rule: nextRule } : row));
	}

	function removeRule(id: string) {
		if (leafTotal <= minRules) return;
		rows = rows.filter((row) => row.id !== id);
	}

	function addGroup() {
		if (!allowGroups || atLimit) return;
		nextGroupSeq += 1;
		const opposite: RuleMatch = match === 'all' ? 'any' : 'all';
		groups = [
			...groups,
			{ id: `group-${Date.now()}-${nextGroupSeq}`, match: opposite, rows: [makeRow()] }
		];
	}

	function updateGroup(id: string, patch: Partial<RuleDraftGroup>) {
		groups = groups.map((group) => (group.id === id ? { ...group, ...patch } : group));
	}

	function addGroupRule(groupId: string) {
		if (atLimit) return;
		groups = groups.map((group) =>
			group.id === groupId ? { ...group, rows: [...group.rows, makeRow()] } : group
		);
	}

	function updateGroupRule(groupId: string, rowId: string, nextRule: AnyRule) {
		groups = groups.map((group) =>
			group.id === groupId
				? {
						...group,
						rows: group.rows.map((row) => (row.id === rowId ? { ...row, rule: nextRule } : row))
					}
				: group
		);
	}

	function removeGroupRule(groupId: string, rowId: string) {
		groups = groups.map((group) =>
			group.id === groupId && group.rows.length > 1
				? { ...group, rows: group.rows.filter((row) => row.id !== rowId) }
				: group
		);
	}

	function removeGroup(groupId: string) {
		const group = groups.find((existing) => existing.id === groupId);
		if (!group || leafTotal - group.rows.length < minRules) return;
		groups = groups.filter((existing) => existing.id !== groupId);
	}

	const canRemoveTop = $derived(leafTotal > minRules);
	const minRulesReason = $derived(
		minRules > 0 ? 'A smart playlist needs at least one rule.' : null
	);
	const removeLockedReason = $derived(
		minRules > 0 && leafTotal <= minRules ? minRulesReason : null
	);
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
			{leafTotal} / {max} rules
		</span>
	</div>

	{#if rows.length === 0 && (!allowGroups || groups.length === 0)}
		<div
			class="rounded-box border border-line bg-base-200 px-4 py-6 text-center text-sm text-muted"
		>
			No rules yet. Add a rule to narrow your {entity}.
		</div>
	{:else}
		{#if rows.length > 0}
			<div class="space-y-2.5">
				{#each rows as row, index (row.id)}
					<RuleRow
						{row}
						{index}
						{entity}
						canRemove={canRemoveTop}
						{removeLockedReason}
						{artistCache}
						error={showErrors ? validateRule(row.rule) : null}
						{allowExtendedTrackFields}
						onchange={(next) => updateRule(row.id, next)}
						{onartistresolved}
						onremove={() => removeRule(row.id)}
					/>
				{/each}
			</div>
		{/if}
		{#if allowGroups && groups.length > 0}
			<div class="space-y-3">
				{#each groups as group, groupIndex (group.id)}
					{@const removeGroupLocked = leafTotal - group.rows.length < minRules}
					<Card variant="flat" padding="sm" class="space-y-2.5">
						<div class="flex flex-wrap items-center justify-between gap-2">
							<div class="flex flex-wrap items-center gap-2">
								<span class="font-mono text-xs font-medium text-muted uppercase">
									Group {groupIndex + 1}
								</span>
								<SegmentedChoice
									label="Group {groupIndex + 1} match mode"
									size="sm"
									options={matchOptions}
									bind:value={() => group.match, (next) => updateGroup(group.id, { match: next })}
								/>
							</div>
							<Button
								variant="ghost"
								size="sm"
								icon={X}
								locked={removeGroupLocked ? minRulesReason : null}
								aria-label="Remove group {groupIndex + 1}"
								onclick={() => removeGroup(group.id)}
							>
								Remove group
							</Button>
						</div>
						<div class="space-y-2.5">
							{#each group.rows as row, rowIndex (row.id)}
								<RuleRow
									{row}
									index={rowIndex}
									{entity}
									canRemove={group.rows.length > 1}
									removeLockedReason={group.rows.length <= 1
										? 'A group needs at least one rule.'
										: null}
									{artistCache}
									error={showErrors ? validateRule(row.rule) : null}
									{allowExtendedTrackFields}
									labelPrefix="Group {groupIndex + 1} rule"
									onchange={(next) => updateGroupRule(group.id, row.id, next)}
									{onartistresolved}
									onremove={() => removeGroupRule(group.id, row.id)}
								/>
							{/each}
						</div>
						<div>
							<Button
								variant="outline"
								size="sm"
								icon={Plus}
								locked={atLimit ? limitReason : null}
								aria-label="Add rule to group {groupIndex + 1}"
								class="max-sm:w-full"
								onclick={() => addGroupRule(group.id)}
							>
								Add rule
							</Button>
						</div>
					</Card>
				{/each}
			</div>
		{/if}
	{/if}

	<div class="flex flex-wrap gap-2">
		<Button
			variant="outline"
			size="md"
			icon={Plus}
			locked={atLimit ? limitReason : null}
			class="max-sm:w-full"
			onclick={addRule}
		>
			Add rule
		</Button>
		{#if allowGroups}
			<Button
				variant="outline"
				size="md"
				icon={Plus}
				locked={atLimit ? limitReason : null}
				class="max-sm:w-full"
				onclick={addGroup}
			>
				Add group
			</Button>
		{/if}
	</div>
</div>
