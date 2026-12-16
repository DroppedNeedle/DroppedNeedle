<!--
	A rule set's path rules in the order they are checked, then the default
	scripts used when none matches, beside a live preview of where each
	release type lands. A rule's Match picks a release type without typing an
	expression; Custom expression shows the condition box. Text typed into a
	multi-disc layout or a custom condition stays for the whole edit when the
	switch goes off or Match changes, in `sessions`, and only what is on is
	saved. `preview` is the naming-rules preview of the same draft.
-->
<script module lang="ts">
	import type { PathRulePresetId } from './pathRulePresets';

	export interface PathRuleSession {
		match?: PathRulePresetId;
		/** A custom condition kept while another Match is picked. */
		custom?: string;
		/** The multi-disc layout, kept while its switch is off. */
		multiDisc?: string;
		multiDiscOn?: boolean;
		open?: boolean;
		/** The template the block tray adds to. */
		target?: 'template' | 'multi_disc';
	}

	export type PathRuleSessions = Record<string, PathRuleSession>;
</script>

<script lang="ts">
	import { tick, untrack } from 'svelte';
	import {
		ArrowDown,
		ArrowUp,
		ChevronDown,
		CircleAlert,
		Copy,
		Disc3,
		Plus,
		RotateCw,
		Trash2,
		TriangleAlert
	} from 'lucide-svelte';

	import type { getNamingRulesPreviewQuery } from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import type {
		ExampleAlbum,
		LibraryManagementProfile,
		PathRule,
		ScriptPreviewFault
	} from '$lib/features/library-management/queries/types';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Popover from '$lib/ui/Popover.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import TextAreaField from '$lib/ui/TextAreaField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createUuid } from '$lib/utils/uuid';

	import ScriptBlockTray from './ScriptBlockTray.svelte';
	import {
		PATH_RULE_PRESETS,
		PRESET_BY_ID,
		faultsNow,
		isPresetLabel,
		placesNow,
		presetOf,
		shadowedBy,
		withDiscFolder
	} from './pathRulePresets';
	import { NAMING_BLOCKS, insertBlock, replaceName, type ScriptBlock } from './scriptBlocks';

	type Organization = LibraryManagementProfile['organization'];
	type Target = 'template' | 'multi_disc';

	interface Props {
		organization: Organization;
		namingScriptOptions: { value: string; label: string }[];
		preview: ReturnType<typeof getNamingRulesPreviewQuery>;
		sessions: PathRuleSessions;
	}

	let {
		organization = $bindable(),
		namingScriptOptions,
		preview,
		sessions = $bindable()
	}: Props = $props();

	const EXAMPLES: { id: ExampleAlbum; type: string; discs: string }[] = [
		{ id: 'one_disc', type: 'Album', discs: '1 disc' },
		{ id: 'two_discs', type: 'Multi-disc album', discs: '2 discs' },
		{ id: 'single', type: 'Single', discs: '1 disc' },
		{ id: 'ep', type: 'EP', discs: '1 disc' },
		{ id: 'live', type: 'Live', discs: '2 discs' },
		{ id: 'demo', type: 'Demo', discs: '1 disc' },
		{ id: 'soundtrack', type: 'Soundtrack', discs: '1 disc' },
		{ id: 'compilation', type: 'Compilation', discs: '1 disc' }
	];
	const QUICK_BLOCKS = [
		'Album artist',
		'Album',
		'Year in brackets',
		'Release type',
		'Disc',
		'Track',
		'Title',
		'Extension',
		'/ new folder',
		'-'
	];
	/** How long an answer may take before the preview dims. */
	const CHECKING_AFTER_MS = 600;

	const matchOptions = PATH_RULE_PRESETS.map((preset) => ({
		value: preset.id,
		label: preset.match,
		group: preset.id === 'multi_disc' || preset.id === 'custom' ? 'Other' : 'Release type'
	}));

	const rules = $derived(organization.path_rules ?? []);
	const answer = $derived(preview.query.data);
	const answeredIds = $derived(answer?.rule_faults.map((fault) => fault.id) ?? []);
	const places = $derived(
		placesNow(
			answeredIds,
			rules.map((rule) => rule.id)
		)
	);
	const faults = $derived(
		faultsNow(
			answer?.rule_faults ?? [],
			rules.map((rule) => rule.id)
		)
	);
	// Only an answer to the rules as they are now opens a rule by itself.
	const currentFaults = $derived(
		faultsNow(
			preview.current?.rule_faults ?? [],
			rules.map((rule) => rule.id)
		)
	);
	/** Each example's answer, with the rule that took it at its place now. */
	const landed = $derived(
		new Map(
			(answer?.samples ?? []).map((entry) => {
				const index = entry.matched_rule_index;
				const now = index === null || index === undefined ? null : (places[index] ?? null);
				return [entry.sample, { ...entry, now }] as const;
			})
		)
	);
	const shadows = $derived(
		shadowedBy(
			rules.map((rule) => (matchOf(rule) === 'custom' ? '' : rule.condition)),
			[...landed.values()].map((entry) => ({
				sample: entry.sample,
				matched_rule_index: entry.now
			}))
		)
	);

	let slow = $state(false);
	$effect(() => {
		if (!preview.query.isFetching) {
			slow = false;
			return;
		}
		const timer = setTimeout(() => (slow = true), CHECKING_AFTER_MS);
		return () => clearTimeout(timer);
	});

	// The template boxes, for putting a block at the cursor; never drawn from.
	const fields: Record<string, HTMLTextAreaElement | null> = {};
	const fieldKey = (rule: PathRule, target: Target) => `${rule.id}:${target}`;

	const sessionOf = (rule: PathRule): PathRuleSession => sessions[rule.id] ?? {};
	const matchOf = (rule: PathRule) => sessionOf(rule).match ?? presetOf(rule.condition);
	const multiDiscOn = (rule: PathRule) =>
		sessionOf(rule).multiDiscOn ?? Boolean(rule.multi_disc_template?.trim());
	const multiDiscOf = (rule: PathRule) =>
		sessionOf(rule).multiDisc ?? rule.multi_disc_template ?? '';
	const targetOf = (rule: PathRule): Target =>
		sessionOf(rule).target === 'multi_disc' && multiDiscOn(rule) ? 'multi_disc' : 'template';
	const hasFault = (index: number) => Boolean(faults[index]);
	const isOpen = (rule: PathRule, index: number) => sessionOf(rule).open ?? hasFault(index);

	// A rule the server finds a fault in opens, and stays open once it is fixed.
	$effect(() => {
		currentFaults.forEach((fault, index) => {
			const rule = rules[index];
			if (fault && rule && sessions[rule.id]?.open === undefined) {
				untrack(() => patch(rule, { open: true }));
			}
		});
	});

	function patch(rule: PathRule, next: PathRuleSession): void {
		sessions[rule.id] = { ...sessionOf(rule), ...next };
	}

	function setRules(next: PathRule[]): void {
		organization.path_rules = next;
	}

	async function reveal(id: string): Promise<void> {
		await tick();
		document.getElementById(`path-rule-${id}`)?.scrollIntoView({ block: 'nearest' });
	}

	function addRule(id: PathRulePresetId): void {
		const preset = PRESET_BY_ID[id];
		const rule: PathRule = {
			id: createUuid(),
			label: preset.label,
			condition: preset.condition,
			template: preset.template
		};
		sessions[rule.id] = { match: id, open: true };
		setRules([...rules, rule]);
		void reveal(rule.id);
	}

	function duplicateRule(rule: PathRule, index: number): void {
		const copy: PathRule = {
			...$state.snapshot(rule),
			id: createUuid(),
			label: `${rule.label} copy`
		};
		sessions[copy.id] = { ...sessionOf(rule), open: true };
		setRules([...rules.slice(0, index + 1), copy, ...rules.slice(index + 1)]);
		void reveal(copy.id);
	}

	function moveRule(from: number, to: number): void {
		if (to < 0 || to >= rules.length || from === to) return;
		const list = [...rules];
		const [rule] = list.splice(from, 1);
		list.splice(to, 0, rule);
		setRules(list);
		void reveal(rule.id);
	}

	function removeRule(id: string): void {
		setRules(rules.filter((rule) => rule.id !== id));
	}

	async function openRule(index: number): Promise<void> {
		const rule = rules[index];
		if (!rule) return;
		patch(rule, { open: true });
		await reveal(rule.id);
	}

	function setMatch(rule: PathRule, next: PathRulePresetId): void {
		const before = matchOf(rule);
		if (next === before) return;
		const kept = before === 'custom' ? { custom: rule.condition } : {};
		if (next === 'custom') rule.condition = sessionOf(rule).custom ?? rule.condition;
		else rule.condition = PRESET_BY_ID[next].condition;
		if (isPresetLabel(rule.label)) rule.label = PRESET_BY_ID[next].label;
		patch(rule, { ...kept, match: next });
	}

	function writeMultiDisc(rule: PathRule, text: string): void {
		if (text.trim()) rule.multi_disc_template = text;
		else delete rule.multi_disc_template;
	}

	function setMultiDisc(rule: PathRule, on: boolean): void {
		const text = multiDiscOf(rule) || withDiscFolder(rule.template);
		patch(rule, { multiDiscOn: on, multiDisc: text, target: on ? 'multi_disc' : 'template' });
		writeMultiDisc(rule, on ? text : '');
	}

	function typeMultiDisc(rule: PathRule, text: string): void {
		patch(rule, { multiDisc: text });
		writeMultiDisc(rule, text);
	}

	async function put(rule: PathRule, block: ScriptBlock): Promise<void> {
		const target = targetOf(rule);
		const box = fields[fieldKey(rule, target)] ?? null;
		const source = target === 'template' ? rule.template : multiDiscOf(rule);
		const { next, from } = insertBlock(
			source,
			box?.selectionStart ?? source.length,
			box?.selectionEnd ?? source.length,
			block.code,
			block.ownLine
		);
		if (target === 'template') rule.template = next;
		else typeMultiDisc(rule, next);
		await tick();
		if (!box) return;
		box.focus();
		box.setSelectionRange(from, from + block.code.length);
	}

	function useSuggestion(
		rule: PathRule,
		field: 'condition' | Target,
		fault: ScriptPreviewFault
	): void {
		const suggestion = fault.suggestion;
		if (!suggestion) return;
		const source =
			field === 'condition'
				? rule.condition
				: field === 'template'
					? rule.template
					: multiDiscOf(rule);
		const fixed = replaceName(source, fault.line, fault.column, suggestion.found, suggestion.name);
		if (fixed === null) return;
		if (field === 'condition') rule.condition = fixed;
		else if (field === 'template') rule.template = fixed;
		else typeMultiDisc(rule, fixed);
	}

	function faultText(fault: ScriptPreviewFault): string {
		const where = `Line ${fault.line}, column ${fault.column}.`;
		return fault.suggestion
			? `"${fault.suggestion.found}" isn't a value. Did you mean "${fault.suggestion.name}"? ${where}`
			: `${fault.message} ${where}`;
	}

	function fieldError(text: string, fault: ScriptPreviewFault | null | undefined): string | null {
		if (!text.trim()) return 'Required';
		return fault ? faultText(fault) : null;
	}

	function neverReachedText(rule: PathRule, catcher: number): string {
		const names = PRESET_BY_ID[presetOf(rule.condition)].examples.map(
			(id) => EXAMPLES.find((example) => example.id === id)?.type ?? id
		);
		const one = names.length === 1;
		const verb = one ? 'example never reaches' : 'examples never reach';
		return `The ${names.join(' and ')} ${verb} this rule. Rule ${catcher + 1} catches ${one ? 'it' : 'them'} first.`;
	}

	const exampleOf = (index: number) => {
		const example = EXAMPLES.find((entry) => landed.get(entry.id)?.now === index);
		const path = example ? landed.get(example.id)?.path : null;
		return example && path ? { type: example.type, path } : null;
	};
</script>

{#snippet fixButton(
	rule: PathRule,
	field: 'condition' | Target,
	fault: ScriptPreviewFault | null | undefined
)}
	{#if fault?.suggestion}
		<div>
			<Button variant="outline" size="xs" onclick={() => useSuggestion(rule, field, fault)}>
				Use "{fault.suggestion.name}"
			</Button>
		</div>
	{/if}
{/snippet}

{#snippet ruleRow(rule: PathRule, index: number)}
	{@const open = isOpen(rule, index)}
	{@const fault = faults[index]}
	{@const catcher = shadows[index]}
	{@const match = matchOf(rule)}
	{@const name = rule.label.trim() || `Rule ${index + 1}`}
	{@const example = exampleOf(index)}
	<li
		id="path-rule-{rule.id}"
		class={['min-w-0 rounded-box border bg-base-200', open ? 'border-edge' : 'border-line']}
	>
		<div class="flex items-center gap-1 py-1.5 pr-1.5 pl-2">
			<span
				class="grid size-7 shrink-0 place-items-center rounded-md border border-line bg-base-300 font-mono text-xs font-semibold"
				aria-hidden="true"
			>
				{index + 1}
			</span>
			<button
				type="button"
				class="rule-toggle"
				aria-expanded={open}
				aria-controls={open ? `path-rule-body-${rule.id}` : undefined}
				onclick={() => patch(rule, { open: !open })}
			>
				<span class="grid min-w-0 flex-1 gap-0.5">
					<span class="flex flex-wrap items-center gap-x-2 gap-y-1">
						<span class="text-sm font-semibold">
							<span class="sr-only">Rule {index + 1}:</span>
							{name}
						</span>
						<StatusChip>{PRESET_BY_ID[match].match}</StatusChip>
						{#if multiDiscOn(rule) && rule.multi_disc_template}
							<StatusChip tone="info" icon={Disc3}>Multi-disc layout</StatusChip>
						{/if}
						{#if fault}
							<StatusChip tone="error" icon={CircleAlert}>Error</StatusChip>
						{/if}
						{#if catcher !== null}
							<StatusChip tone="warning" icon={TriangleAlert}>Never reached</StatusChip>
						{/if}
					</span>
					{#if !open}
						<span class="truncate font-mono text-xs text-muted">{rule.template}</span>
					{/if}
				</span>
				<ChevronDown
					class="size-4 shrink-0 text-muted transition-transform {open ? 'rotate-180' : ''}"
					aria-hidden="true"
				/>
			</button>
			<IconButton
				shape="square"
				icon={ArrowUp}
				label="Move {name} up"
				disabled={index === 0}
				onclick={() => moveRule(index, index - 1)}
			/>
			<IconButton
				shape="square"
				icon={ArrowDown}
				label="Move {name} down"
				disabled={index === rules.length - 1}
				onclick={() => moveRule(index, index + 1)}
			/>
		</div>

		{#if open}
			<div
				id="path-rule-body-{rule.id}"
				class="grid min-w-0 grid-cols-[minmax(0,1fr)] gap-4 border-t border-line p-3.5"
				role="group"
				aria-label="Rule {index + 1}, {name}"
			>
				{#if catcher !== null}
					<div
						class="flex items-start gap-2.5 rounded-field border border-warning px-3 py-2.5 text-sm"
						role="status"
					>
						<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
						<div class="flex min-w-0 flex-1 flex-wrap items-center justify-between gap-2">
							<span>{neverReachedText(rule, catcher)}</span>
							<Button
								variant="outline"
								size="xs"
								icon={ArrowUp}
								onclick={() => moveRule(index, catcher)}
							>
								Move above rule {catcher + 1}
							</Button>
						</div>
					</div>
				{/if}

				<div class="grid gap-3 sm:grid-cols-2">
					<SelectField
						label="Match"
						options={matchOptions}
						bind:value={() => match, (next) => setMatch(rule, next)}
					/>
					<TextField
						label="Name"
						error={rule.label.trim() ? null : 'Required'}
						bind:value={rule.label}
					/>
				</div>

				{#if match === 'custom'}
					<div class="grid gap-2">
						<TextField
							label="Condition expression"
							mono
							help="A script expression that is true for the albums this rule takes."
							error={fieldError(rule.condition, fault?.condition_fault)}
							bind:value={rule.condition}
						/>
						{@render fixButton(rule, 'condition', fault?.condition_fault)}
					</div>
				{/if}

				<div class="grid gap-2" onfocusin={() => patch(rule, { target: 'template' })}>
					<TextAreaField
						label="Path template"
						mono
						rows={1}
						error={fieldError(rule.template, fault?.template_fault)}
						bind:element={
							() => fields[fieldKey(rule, 'template')] ?? null,
							(element) => (fields[fieldKey(rule, 'template')] = element)
						}
						bind:value={rule.template}
					/>
					{@render fixButton(rule, 'template', fault?.template_fault)}
				</div>

				<ToggleRow
					label="Different layout for multi-disc releases"
					description={multiDiscOn(rule)
						? 'Used when the release has more than one disc.'
						: 'Off - multi-disc releases use the path template.'}
					bind:checked={() => multiDiscOn(rule), (on) => setMultiDisc(rule, on)}
				>
					{#snippet control()}
						{#if multiDiscOn(rule)}
							<div
								class="grid w-full gap-2"
								onfocusin={() => patch(rule, { target: 'multi_disc' })}
							>
								<TextAreaField
									label="Multi-disc template"
									mono
									rows={1}
									error={fault?.multi_disc_fault ? faultText(fault.multi_disc_fault) : null}
									bind:element={
										() => fields[fieldKey(rule, 'multi_disc')] ?? null,
										(element) => (fields[fieldKey(rule, 'multi_disc')] = element)
									}
									bind:value={() => multiDiscOf(rule), (text) => typeMultiDisc(rule, text)}
								/>
								{@render fixButton(rule, 'multi_disc', fault?.multi_disc_fault)}
							</div>
						{/if}
					{/snippet}
				</ToggleRow>

				<ScriptBlockTray
					groups={NAMING_BLOCKS}
					target={targetOf(rule) === 'multi_disc' ? 'to Multi-disc template' : 'to Path template'}
					quick={QUICK_BLOCKS}
					onput={(block) => put(rule, block)}
				/>

				{#if example}
					<p class="text-xs text-muted xl:hidden">
						Example, {example.type}:
						<span class="font-mono text-sm break-all text-base-content">{example.path}</span>
					</p>
				{/if}

				<div class="flex flex-wrap items-center justify-between gap-2">
					<Button
						variant="danger-ghost"
						size="xs"
						icon={Trash2}
						onclick={() => removeRule(rule.id)}
					>
						Remove rule
					</Button>
					<Button variant="ghost" size="xs" icon={Copy} onclick={() => duplicateRule(rule, index)}>
						Duplicate
					</Button>
				</div>
			</div>
		{/if}
	</li>
{/snippet}

<div
	class="grid min-w-0 grid-cols-[minmax(0,1fr)] items-start gap-5 xl:grid-cols-[minmax(0,1fr)_25rem]"
>
	<Card
		as="section"
		variant="bordered"
		padding="md"
		class="min-w-0"
		aria-labelledby="path-rules-heading"
	>
		<h3 id="path-rules-heading" class="text-sm font-semibold">Path rules</h3>
		<p class="mt-0.5 text-xs text-muted">
			Checked top to bottom. The first match decides where an album goes.
		</p>

		<div class="mt-3.5 grid min-w-0 grid-cols-[minmax(0,1fr)] gap-2">
			{#if rules.length === 0}
				<div
					class="grid min-w-0 grid-cols-[minmax(0,1fr)] gap-3 rounded-box border border-line p-4"
				>
					<p class="text-sm text-muted">
						No path rules yet. Every album uses the default scripts below.
					</p>
					<div class="flex flex-wrap gap-2">
						{#each PATH_RULE_PRESETS.filter((preset) => preset.id !== 'multi_disc') as preset (preset.id)}
							<Button variant="outline" size="sm" icon={Plus} onclick={() => addRule(preset.id)}>
								{preset.match}
							</Button>
						{/each}
					</div>
				</div>
			{:else}
				<ol class="grid min-w-0 grid-cols-[minmax(0,1fr)] gap-2">
					{#each rules as rule, index (rule.id)}
						{@render ruleRow(rule, index)}
					{/each}
				</ol>
				<div>
					<Popover label="Add rule" title="Add a rule" icon={Plus} size="sm" caret align="start">
						{#snippet children(close)}
							<div class="grid gap-1 p-1">
								{#each ['Release type', 'Other'] as group (group)}
									<p class="px-2 pt-1 text-xs text-muted">{group}</p>
									{#each matchOptions.filter((option) => option.group === group) as option (option.value)}
										<Button
											variant="ghost"
											size="sm"
											class="justify-start"
											onclick={() => {
												close();
												addRule(option.value);
											}}
										>
											{option.label}
										</Button>
									{/each}
								{/each}
							</div>
						{/snippet}
					</Popover>
				</div>
			{/if}

			<div class="grid gap-3 rounded-box border border-line bg-base-300 p-3.5">
				<div>
					<h4 class="text-sm font-semibold">If no rule matches</h4>
					<p class="text-xs text-muted">Albums use the default scripts.</p>
				</div>
				<div class="grid gap-3 sm:grid-cols-2">
					<SelectField
						label="Default script"
						options={namingScriptOptions}
						bind:value={organization.naming_script_id}
					/>
					<SelectField
						label="Multi-disc script"
						options={[{ value: '', label: 'Use the default script' }, ...namingScriptOptions]}
						bind:value={
							() => organization.multi_disc_naming_script_id ?? '',
							(id) => (organization.multi_disc_naming_script_id = id || null)
						}
					/>
				</div>
			</div>
		</div>
	</Card>

	<aside
		class="grid min-w-0 grid-cols-[minmax(0,1fr)] gap-2 rounded-box bg-base-300 px-4 py-3.5 xl:sticky xl:top-0 xl:max-h-[35rem] xl:overflow-y-auto"
		aria-labelledby="path-preview-heading"
	>
		<div class="grid gap-0.5">
			<div class="flex items-center justify-between gap-2">
				<p id="path-preview-heading" class="preview-caption">
					<span class={['preview-dot', slow && 'preview-dot-stale']} aria-hidden="true"></span>
					Where each type lands
				</p>
				{#if slow}
					<span class="text-xs text-muted">Checking...</span>
				{/if}
			</div>
			<p class="text-xs text-muted">Example albums. Nothing is written.</p>
		</div>

		{#if preview.query.isError}
			<div
				class="flex flex-wrap items-center justify-between gap-2 rounded-field border border-line px-3 py-2 text-sm"
				role="alert"
			>
				<span>Couldn't check the paths.</span>
				<Button variant="outline" size="xs" icon={RotateCw} onclick={() => preview.query.refetch()}>
					Retry
				</Button>
			</div>
		{/if}

		<ul class={['grid', slow && 'text-muted']}>
			{#each EXAMPLES as example (example.id)}
				{@const entry = landed.get(example.id)}
				{@const rule = entry?.now === null || entry?.now === undefined ? null : rules[entry.now]}
				<li class="grid gap-1 border-t border-line py-2.5 first:border-t-0">
					<div class="flex flex-wrap items-center gap-x-2 gap-y-1.5">
						<span class="text-sm font-semibold">{example.type}</span>
						<span class="font-mono text-xs text-muted">{example.discs}</span>
						<span class="ml-auto flex flex-wrap gap-1.5">
							{#if rule && entry?.now !== null && entry?.now !== undefined}
								{@const at = entry.now}
								<Button
									variant="outline"
									size="xs"
									pill
									aria-label="Rule {at + 1}, {rule.label}"
									onclick={() => openRule(at)}
								>
									Rule {at + 1}<span aria-hidden="true">&nbsp;·&nbsp;</span>{rule.label}
								</Button>
								{#if entry.used_multi_disc}
									<StatusChip tone="info" icon={Disc3}>Multi-disc layout</StatusChip>
								{/if}
							{:else if entry}
								<StatusChip>
									{entry.used_multi_disc ? 'Multi-disc script' : 'Default script'}
								</StatusChip>
							{/if}
						</span>
					</div>
					{#if !entry}
						{#if !preview.query.isError}
							<p class="text-sm text-muted">Checking...</p>
						{/if}
					{:else if entry.path}
						<p class="font-mono text-sm break-all">
							<span class="text-muted">/music/</span>{entry.path}
						</p>
					{:else if entry.fault}
						<p
							class={[
								'flex items-start gap-1.5 text-sm',
								entry.empty_name_parts ? 'text-warning' : 'text-error'
							]}
						>
							<CircleAlert class="mt-0.5 size-4 shrink-0" aria-hidden="true" />
							<span>{entry.fault.suggestion ? faultText(entry.fault) : entry.fault.message}</span>
						</p>
					{/if}
				</li>
			{/each}
		</ul>
	</aside>
</div>

<style>
	.rule-toggle {
		display: flex;
		flex: 1;
		min-width: 0;
		min-height: 2.75rem;
		align-items: center;
		gap: 0.5rem;
		padding: 0.25rem 0.375rem;
		border-radius: var(--radius-field);
		text-align: left;
		cursor: pointer;
	}

	.rule-toggle:hover {
		background: var(--color-base-300);
	}

	.rule-toggle:focus-visible {
		outline: 2px solid var(--color-focus);
		outline-offset: 1px;
	}

	.preview-caption {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		font-size: 0.75rem;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--color-muted);
	}

	.preview-dot {
		width: 0.5rem;
		height: 0.5rem;
		border-radius: 999px;
		background: var(--color-primary);
	}

	.preview-dot-stale {
		background: var(--color-muted);
	}
</style>
