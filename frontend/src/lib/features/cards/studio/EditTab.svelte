<!--
	Edit: the selected block. The source it reads, as its sentence; its own
	words; which field it shows; the looks its kind has; the sizes it shows
	at; and Move up, Move down, Duplicate and Delete.
-->
<script lang="ts">
	import {
		ArrowDown,
		ArrowUp,
		ChevronDown,
		ChevronRight,
		Code2,
		Copy,
		Plus,
		Trash2
	} from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import Input from '$lib/ui/Input.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import TextAreaField from '$lib/ui/TextAreaField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { hidesWhenEmpty, option, textOption } from '../visual/blockData';
	import {
		BLOCK_LABELS,
		BREAKPOINTS,
		BREAKPOINT_SHORT,
		DATA_BLOCKS,
		VISUAL_LIMITS,
		customBlockCount,
		sourceById,
		sourceLetter,
		type VisualBlock
	} from '../visual/document';
	import { NONE_HIDDEN } from '../visual/layout';
	import {
		KIND_FIELDS,
		KIND_LABELS,
		figuresOf,
		kindOf,
		metersOf,
		sourceSummary
	} from '../visual/sources';
	import type { StudioChoices } from './choices.svelte';
	import SourceSentence from './SourceSentence.svelte';
	import { sourceKindFor, suits, type StudioDraft } from './studio.svelte';

	interface Props {
		draft: StudioDraft;
		choices: StudioChoices;
		house: boolean;
		/** Ids of blocks currently hidden whole by plate overflow. */
		hiddenIds?: ReadonlySet<string>;
		/** False when the proof is already at its 3-row maximum. */
		canRaiseRows?: boolean;
		/** Inside an expanded Hierarchy Inspector row (suppresses the duplicate title). */
		embedded?: boolean;
		/** Opens the mini Code Studio for a Custom block. */
		oneditcode?: (id: string) => void;
		/** Called after Duplicate creates and selects a copy. */
		onduplicated?: () => void;
	}

	let {
		draft,
		choices,
		house,
		hiddenIds = NONE_HIDDEN,
		canRaiseRows = true,
		embedded = false,
		oneditcode,
		onduplicated
	}: Props = $props();

	const NOTE_MAX = 140;
	const CUSTOM_HEIGHTS = [
		{ value: '64', label: '64px' },
		{ value: '112', label: '112px' },
		{ value: '168', label: '168px' },
		{ value: '224', label: '224px' }
	];
	let sourceExpanded = $state(false);
	const block = $derived(draft.block);
	const source = $derived(block ? sourceById(draft.definition, block.source) : null);
	const sourceKind = $derived(source ? kindOf(source.read) : null);
	const reads = $derived(
		block ? block.kind !== 'note' && block.kind !== 'rule' && block.kind !== 'custom' : false
	);
	const needsSource = $derived(block ? DATA_BLOCKS.has(block.kind) : false);
	const canHideWhenEmpty = $derived(
		block
			? DATA_BLOCKS.has(block.kind) ||
					((block.kind === 'headline' || block.kind === 'kicker') &&
						Boolean(block.source) &&
						!block.text?.trim())
			: false
	);
	const customFull = $derived(customBlockCount(draft.definition) >= VISUAL_LIMITS.customBlocks);

	function customAccessSummary(target: VisualBlock): string {
		const c = target.code;
		if (!c) return 'No reads, actions, or storage enabled.';
		const parts: string[] = [];
		if (c.reads?.length) parts.push(`Reads: ${c.reads.join(', ')}`);
		if (c.does?.length) parts.push(`Actions: ${c.does.join(', ')}`);
		if (c.storage) parts.push('Storage on');
		if (c.plugins?.length) {
			parts.push(
				`${c.plugins.length} ${c.plugins.length === 1 ? 'plugin route' : 'plugin routes'}`
			);
		}
		if (c.feeds?.length) {
			parts.push(`${c.feeds.length} ${c.feeds.length === 1 ? 'feed' : 'feeds'}`);
		}
		return parts.length ? parts.join(' · ') : 'No reads, actions, or storage enabled.';
	}

	function setCustomHeight(id: string, raw: number) {
		if (!Number.isFinite(raw)) return;
		const clamped = Math.min(
			VISUAL_LIMITS.customMaxHeight,
			Math.max(VISUAL_LIMITS.customMinHeight, Math.round(raw))
		);
		draft.updateCustomCode(id, { height: clamped });
	}

	const sourceOptions = $derived.by(() => {
		if (!block) return [];
		const listed = draft.definition.sources
			.filter((each) => suits(block.kind, kindOf(each.read)))
			.map((each) => {
				const kind = kindOf(each.read);
				const shortLabel = kind ? KIND_LABELS[kind] : sourceSummary(each);
				return {
					value: each.id,
					label: `Source ${sourceLetter(each.id)} · ${shortLabel}`
				};
			});
		return needsSource ? listed : [{ value: '', label: 'Nothing: its own words' }, ...listed];
	});

	const fieldOptions = $derived.by(() => {
		if (!block || !sourceKind) return [];
		const fields =
			block.kind === 'figure'
				? figuresOf(sourceKind)
				: block.kind === 'meter'
					? metersOf(sourceKind)
					: block.kind === 'kicker' || block.kind === 'headline'
						? KIND_FIELDS[sourceKind]
						: [];
		return fields.map((field) => ({ value: field.id, label: field.label }));
	});

	const ORDER_BUTTONS = [
		{ value: 'play', label: 'Play' },
		{ value: 'shuffle', label: 'Shuffle' },
		{ value: 'open', label: 'Open' }
	];

	function shows(target: VisualBlock, at: (typeof BREAKPOINTS)[number]): boolean {
		return !target.show_at?.length || target.show_at.includes(at);
	}

	function newSource(target: VisualBlock) {
		const kind = sourceKindFor(target.kind);
		const added = draft.addSource(kind, target.kind === 'shelf' ? { limit: 4 } : undefined);
		if (added) {
			const defaultField = target.kind === 'kicker' ? KIND_FIELDS[kind][0]?.id : undefined;
			draft.update(target.id, { source: added.id, field: defaultField });
		}
	}
</script>

{#if !block}
	<div class="dn-studio-edit">
		<p class="dn-studio-group">Inspector</p>
		<p class="dn-studio-hint">Pick a block to edit it, or press Add block below.</p>
	</div>
{:else}
	{@const id = block.id}
	<div class="dn-studio-edit">
		{#if !embedded}
			<p class="dn-studio-group">Selected · {BLOCK_LABELS[block.kind]}</p>
		{/if}
		{#if hiddenIds.has(id)}
			<p class="dn-studio-hint">
				{canRaiseRows
					? 'Too tall to fit at this size. Raise rows or move it up.'
					: 'Too tall to fit at 3 rows. Move it up or shorten this card.'}
			</p>
		{/if}

		{#if reads}
			<div class="dn-studio-edit__source">
				{#if sourceOptions.length}
					<SelectField
						label="Reads"
						size="sm"
						options={sourceOptions}
						bind:value={
							() => block.source ?? '',
							(next: string) => {
								const nextSource = next ? sourceById(draft.definition, next) : null;
								const nextKind = nextSource ? kindOf(nextSource.read) : null;
								const defaultField =
									block.kind === 'kicker' && nextKind ? KIND_FIELDS[nextKind][0]?.id : undefined;
								draft.update(id, { source: next || undefined, field: defaultField });
								if (!next && !DATA_BLOCKS.has(block.kind)) {
									draft.setOption(id, 'hide_when_empty', undefined);
								}
							}
						}
					/>
				{/if}
				{#if source}
					{#if embedded}
						<div class="dn-studio-edit__source-fold">
							<button
								type="button"
								class="dn-studio-edit__source-toggle"
								aria-expanded={sourceExpanded}
								onclick={() => (sourceExpanded = !sourceExpanded)}
							>
								<span class="dn-studio-edit__source-sum">{sourceSummary(source)}</span>
								<span class="dn-studio-edit__source-act">
									{sourceExpanded ? 'Done' : 'Edit source'}
									{#if sourceExpanded}
										<ChevronDown class="size-3.5" aria-hidden="true" />
									{:else}
										<ChevronRight class="size-3.5" aria-hidden="true" />
									{/if}
								</span>
							</button>
							{#if sourceExpanded}
								<div class="dn-studio-edit__source-body">
									<SourceSentence {draft} {source} {choices} {house} />
								</div>
							{/if}
						</div>
					{:else}
						<SourceSentence {draft} {source} {choices} {house} />
					{/if}
				{:else if needsSource}
					<p class="dn-studio-hint">This block reads a source. Add one to fill it in.</p>
				{/if}
				{#if draft.definition.sources.length < VISUAL_LIMITS.sources}
					<div>
						<Button variant="ghost" size="xs" icon={Plus} onclick={() => newSource(block)}>
							New source
						</Button>
					</div>
				{/if}
			</div>
		{/if}

		{#if block.kind === 'kicker' || block.kind === 'headline'}
			<TextField
				label="Words"
				maxlength={VISUAL_LIMITS.text}
				help={source ? 'Leave empty to show its source.' : undefined}
				bind:value={() => block.text ?? '', (next: string) => draft.update(id, { text: next })}
			/>
		{:else if block.kind === 'note'}
			<TextAreaField
				label="Words"
				rows={3}
				maxlength={NOTE_MAX}
				capped
				bind:value={() => block.text ?? '', (next: string) => draft.update(id, { text: next })}
			/>
			<SelectField
				label="Look"
				size="sm"
				options={[
					{ value: 'plain', label: 'Plain text' },
					{ value: 'tape', label: 'Ink tape' },
					{ value: 'acid', label: 'Acid tape' },
					{ value: 'callout', label: 'Callout' }
				]}
				bind:value={
					() => textOption(block, 'look', 'plain'),
					(next: string) => draft.setOption(id, 'look', next === 'plain' ? null : next)
				}
			/>
		{:else if block.kind === 'figure'}
			<TextField
				label="Word beside it"
				maxlength={24}
				help="Leave empty for its own word."
				bind:value={() => block.text ?? '', (next: string) => draft.update(id, { text: next })}
			/>
		{/if}

		{#if fieldOptions.length}
			<SelectField
				label="Shows"
				size="sm"
				options={fieldOptions}
				bind:value={
					() => block.field ?? fieldOptions[0]?.value ?? '',
					(next: string) => draft.update(id, { field: next })
				}
			/>
		{/if}

		{#if block.kind === 'cover'}
			<SegmentedChoice
				label="Size"
				size="sm"
				options={[
					{ value: 'sm', label: 'Small' },
					{ value: 'md', label: 'Medium' },
					{ value: 'lg', label: 'Large' }
				]}
				bind:value={
					() => textOption(block, 'size', 'md'), (next: string) => draft.setOption(id, 'size', next)
				}
			/>
			<ToggleRow
				label="Sleeve and record"
				description="From 1/2 up."
				bind:checked={
					() => option(block, 'sleeve') === true,
					(on: boolean) => draft.setOption(id, 'sleeve', on ? true : null)
				}
			/>
		{:else if block.kind === 'shelf'}
			<SegmentedChoice
				label="Show as"
				size="sm"
				options={[
					{ value: 'list', label: 'List' },
					{ value: 'covers', label: 'Covers' }
				]}
				bind:value={
					() => textOption(block, 'show', 'list'),
					(next: string) => draft.setOption(id, 'show', next === 'list' ? null : next)
				}
			/>
		{:else if block.kind === 'buttons'}
			<div class="dn-studio-edit__pair">
				<SelectField
					label="First button"
					size="sm"
					options={ORDER_BUTTONS}
					bind:value={
						() => textOption(block, 'first', 'play'),
						(next: string) => draft.setOption(id, 'first', next)
					}
				/>
				<SelectField
					label="Second button"
					size="sm"
					options={[{ value: 'none', label: 'None' }, ...ORDER_BUTTONS]}
					bind:value={
						() => textOption(block, 'second', 'open'),
						(next: string) => draft.setOption(id, 'second', next)
					}
				/>
			</div>
			<p class="dn-studio-hint">A card has one acid button: its first Play or Shuffle.</p>
		{:else if block.kind === 'rule'}
			<SegmentedChoice
				label="Line"
				size="sm"
				options={[
					{ value: 'hairline', label: 'Hairline' },
					{ value: 'dotted', label: 'Dotted' },
					{ value: 'barcode', label: 'Barcode' }
				]}
				bind:value={
					() => textOption(block, 'look', 'hairline'),
					(next: string) => draft.setOption(id, 'look', next)
				}
			/>
		{:else if block.kind === 'custom'}
			{@const currentHeight = block.code?.height ?? VISUAL_LIMITS.customDefaultHeight}
			<TextField
				label="Label"
				maxlength={40}
				bind:value={() => block.text ?? '', (next: string) => draft.update(id, { text: next })}
			/>
			<div class="dn-studio-edit__height">
				<p class="dn-studio-group">Height</p>
				<div class="dn-studio-edit__height-row">
					<SegmentedChoice
						label="Height preset"
						size="xs"
						options={CUSTOM_HEIGHTS}
						value={String(currentHeight)}
						onchange={(next) => setCustomHeight(id, Number(next))}
					/>
					<Input
						type="number"
						label="Height in pixels"
						size="sm"
						mono
						min={VISUAL_LIMITS.customMinHeight}
						max={VISUAL_LIMITS.customMaxHeight}
						class="w-20"
						value={currentHeight}
						onchange={(event) => {
							const parsed = Number((event.currentTarget as HTMLInputElement).value);
							if (Number.isFinite(parsed)) setCustomHeight(id, parsed);
						}}
					/>
				</div>
			</div>
			<p class="dn-studio-hint">{customAccessSummary(block)}</p>
			<Button
				variant="outline"
				size="sm"
				icon={Code2}
				class="w-full justify-center"
				onclick={() => oneditcode?.(id)}
			>
				Edit code
			</Button>
		{/if}

		{#if canHideWhenEmpty}
			<ToggleRow
				label="Hide when empty"
				description="Hide on Home when nothing is showing."
				bind:checked={
					() => hidesWhenEmpty(block),
					(checked: boolean) => draft.setOption(id, 'hide_when_empty', checked ? true : undefined)
				}
			/>
		{/if}

		<div>
			<p class="dn-studio-group">Show at</p>
			<div class="dn-studio-edit__chips" role="group" aria-label="Show at">
				{#each BREAKPOINTS as at (at)}
					{@const on = shows(block, at)}
					<Button
						variant="ghost"
						size="xs"
						pill
						active={on}
						aria-pressed={on}
						onclick={() => draft.showAt(id, at, !on)}
					>
						{BREAKPOINT_SHORT[at]}
					</Button>
				{/each}
			</div>
		</div>

		<div class="dn-studio-edit__acts">
			<Button variant="outline" size="xs" icon={ArrowUp} onclick={() => draft.move(id, -1)}>
				Move up
			</Button>
			<Button variant="outline" size="xs" icon={ArrowDown} onclick={() => draft.move(id, 1)}>
				Move down
			</Button>
			<Button
				variant="outline"
				size="xs"
				icon={Copy}
				disabled={block.kind === 'custom' && customFull}
				onclick={() => {
					draft.duplicate(id);
					onduplicated?.();
				}}
			>
				Duplicate
			</Button>
			<Button variant="danger-ghost" size="xs" icon={Trash2} onclick={() => draft.remove(id)}>
				Delete
			</Button>
		</div>
	</div>
{/if}

<style>
	.dn-studio-edit {
		display: grid;
		gap: 0.875rem;
	}
	.dn-studio-edit__source {
		display: grid;
		gap: 0.5rem;
	}
	.dn-studio-edit__source-fold {
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field, 0.5rem);
		background: var(--color-base-200);
	}
	.dn-studio-edit__source-toggle {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
		width: 100%;
		padding: 0.4375rem 0.625rem;
		border: 0;
		border-radius: calc(var(--radius-field, 0.5rem) - 1px);
		background: transparent;
		color: inherit;
		font-size: 0.75rem;
		text-align: left;
		cursor: pointer;
	}
	.dn-studio-edit__source-toggle:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: -2px;
	}
	.dn-studio-edit__source-sum {
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		color: var(--dn-muted);
	}
	.dn-studio-edit__source-act {
		display: inline-flex;
		align-items: center;
		gap: 0.125rem;
		flex-shrink: 0;
		font-family: var(--font-mono);
		font-size: 0.625rem;
		font-weight: 700;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--color-base-content);
	}
	.dn-studio-edit__source-body {
		padding: 0.625rem;
		border-top: 1px solid var(--dn-line);
		border-radius: 0 0 calc(var(--radius-field, 0.5rem) - 1px)
			calc(var(--radius-field, 0.5rem) - 1px);
		background: var(--color-base-100);
	}
	.dn-studio-edit__pair {
		display: grid;
		grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
		gap: 0.625rem;
	}
	.dn-studio-edit__chips,
	.dn-studio-edit__acts {
		display: flex;
		flex-wrap: wrap;
		gap: 0.375rem;
	}
	.dn-studio-edit__height {
		display: grid;
		gap: 0.25rem;
	}
	.dn-studio-edit__height-row {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
	}
</style>
