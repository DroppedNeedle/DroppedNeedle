<script lang="ts" generics="T extends BoardItemMeta">
	import { tick } from 'svelte';
	import { ChevronDown, ChevronUp, Ellipsis, EyeOff, GripVertical, Pencil } from 'lucide-svelte';
	import Button from '../Button.svelte';
	import IconButton from '../IconButton.svelte';
	import SegmentedChoice from '../SegmentedChoice.svelte';
	import { reduceSlips, slipSize, widthChoices, type SlipAction } from './boardEngine';
	import type { BoardItemMeta, BoardWidth, PackedItem } from './layout';

	interface Props {
		domIds: readonly string[];
		byId: ReadonlyMap<string, PackedItem<T>>;
		shown: readonly T[];
		packedLength: number;
		label: string;
		helpId: string;
		liftedId: string | null;
		carriedId: string | null;
		slipMark: number | null;
		boardEl: HTMLElement | null;
		root: HTMLElement | null;
		track: (id: string) => (node: HTMLElement) => () => void;
		handleLabel: (entry: PackedItem<T>) => string;
		focusHandle: (id: string) => void;
		announce: (message: string) => void;
		onslipdown: (event: PointerEvent, id: string) => void;
		oncarrystart: (event: PointerEvent, id: string) => void;
		oncarrymove: (event: PointerEvent) => void;
		oncarryend: (event: PointerEvent, commit: boolean) => void;
		onhandlekey: (event: KeyboardEvent, id: string) => void;
		onhandleblur: (id: string) => void;
		onchange?: (items: T[]) => void;
		onhide?: (item: T, index: number) => void;
		onedit?: (item: T) => void;
	}

	let {
		domIds,
		byId,
		shown,
		packedLength,
		label,
		helpId,
		liftedId,
		carriedId,
		slipMark,
		boardEl = $bindable(null),
		root,
		track,
		handleLabel,
		focusHandle,
		announce,
		onslipdown,
		oncarrystart,
		oncarrymove,
		oncarryend,
		onhandlekey,
		onhandleblur,
		onchange,
		onhide,
		onedit
	}: Props = $props();

	let openOptions = $state<string | null>(null);

	async function slipAction(action: SlipAction): Promise<void> {
		const result = reduceSlips(shown, action);
		announce(result.announcement);
		if (!result.changed) return;
		if (result.hidden) {
			onhide?.(result.hidden.item, result.hidden.index);
			if (openOptions === result.hidden.item.id) openOptions = null;
			await tick();
			if (result.focusId) focusHandle(result.focusId);
			return;
		}
		onchange?.(result.items.slice());
		await tick();
		const active = document.activeElement;
		if (
			!(active instanceof HTMLElement) ||
			!root?.contains(active) ||
			active.matches(':disabled')
		) {
			focusHandle(action.id);
		}
	}

	function rowChoices(item: T): { value: string; label: string }[] {
		const choices = [];
		for (let rows = item.minRows; rows <= item.maxRows; rows += 1) {
			choices.push({ value: String(rows), label: String(rows) });
		}
		return choices;
	}
</script>

<ol class="dn-board-slips" bind:this={boardEl} aria-label={label}>
	{#each domIds as id (id)}
		{@const entry = byId.get(id)}
		{#if entry}
			{@const item = entry.item}
			{@const optionsId = `${helpId}-options-${id}`}
			<li
				class="dn-board-phone-slip"
				class:is-lifted={liftedId === id || carriedId === id}
				data-unavailable={item.available ? undefined : ''}
				style:order={entry.index}
				{@attach track(id)}
				onpointerdown={(event) => onslipdown(event, id)}
				onpointermove={oncarrymove}
				onpointerup={(event) => oncarryend(event, true)}
				onpointercancel={(event) => oncarryend(event, false)}
				onlostpointercapture={(event) => oncarryend(event, false)}
			>
				<button
					type="button"
					class="dn-board-grip"
					data-board-handle
					aria-roledescription="movable widget"
					aria-label={handleLabel(entry)}
					aria-describedby={helpId}
					onpointerdown={(event) => {
						event.stopPropagation();
						oncarrystart(event, id);
					}}
					onkeydown={(event) => onhandlekey(event, id)}
					onfocusout={() => onhandleblur(id)}
				>
					<GripVertical class="size-5" aria-hidden="true" />
				</button>
				<span class="dn-board-slip-text">
					<span class="dn-board-slip-name">{item.title}</span>
					<span class="dn-board-slip-size">{slipSize(item, entry.paired)}</span>
					{#if item.tapeNote}
						<span class="dn-board-slip-reason">{item.tapeNote}</span>
					{/if}
					{#if !item.available && item.unavailableReason}
						<span class="dn-board-slip-reason">
							{item.unavailableReason}{#if item.unavailableFix}&nbsp;-&nbsp;<a
									class="text-primary underline"
									href={item.unavailableFix.href}
								>
									{item.unavailableFix.label}
								</a>{/if}
						</span>
					{/if}
				</span>
				<IconButton
					label="Move {item.title} up"
					icon={ChevronUp}
					disabled={entry.index === 0}
					onclick={() => slipAction({ type: 'moveUp', id })}
				/>
				<IconButton
					label="Move {item.title} down"
					icon={ChevronDown}
					disabled={entry.index === packedLength - 1}
					onclick={() => slipAction({ type: 'moveDown', id })}
				/>
				<IconButton
					label="Options for {item.title}"
					icon={Ellipsis}
					aria-expanded={openOptions === id}
					aria-controls={openOptions === id ? optionsId : undefined}
					onclick={() => (openOptions = openOptions === id ? null : id)}
				/>
				{#if openOptions === id}
					<div class="dn-board-slip-options" id={optionsId}>
						{#if item.maxRows > item.minRows}
							<div class="dn-board-slip-option">
								<span>Rows</span>
								<SegmentedChoice
									label="Rows"
									options={rowChoices(item)}
									value={String(item.rows)}
									onchange={(rows) => slipAction({ type: 'setRows', id, rows: Number(rows) })}
								/>
							</div>
						{/if}
						{#if item.allowedWidths.length > 1}
							<div class="dn-board-slip-option">
								<span>Width on wider screens</span>
								<SegmentedChoice
									label="Width on wider screens"
									options={widthChoices(item)}
									value={item.width}
									onchange={(width: BoardWidth) => slipAction({ type: 'setWidth', id, width })}
								/>
							</div>
						{/if}
						<div class="flex flex-wrap justify-end gap-2">
							{#if item.editableCustom && onedit}
								<Button variant="ghost" size="sm" icon={Pencil} onclick={() => onedit?.(item)}>
									Edit widget
								</Button>
							{/if}
							{#if onhide}
								<Button
									variant="ghost"
									size="sm"
									icon={EyeOff}
									onclick={() => slipAction({ type: 'hide', id })}
								>
									Hide
								</Button>
							{/if}
						</div>
					</div>
				{/if}
			</li>
		{/if}
	{/each}
</ol>
{#if slipMark !== null}
	<div class="dn-board-slip-drop" aria-hidden="true" style:top="{slipMark}px"></div>
{/if}
