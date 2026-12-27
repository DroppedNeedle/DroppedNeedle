<script lang="ts" generics="T extends BoardItemMeta">
	import type { Snippet } from 'svelte';
	import { Pencil, X } from 'lucide-svelte';
	import Tape from '../Tape.svelte';
	import { canResize, sizeWords, tapeSize } from './boardEngine';
	import {
		perRowFor,
		type BoardItemMeta,
		type BoardWidgetContext,
		type PackedItem
	} from './layout';
	import type { DropMark } from './boardFlip';
	import type { ResizeGhost } from './boardResize.svelte';

	interface Props {
		domIds: readonly string[];
		byId: ReadonlyMap<string, PackedItem<T>>;
		tracks: number;
		across: number;
		emptyRows: readonly number[];
		lastRow: number;
		label: string;
		helpId: string;
		tapeLook: 'acid' | 'inverse';
		entering: boolean;
		landingId: string | null;
		carriedId: string | null;
		resizingId: string | null;
		dropMark: DropMark | null;
		resizeGhost: ResizeGhost | null;
		boardEl: HTMLElement | null;
		widget: Snippet<[BoardWidgetContext<T>]>;
		track: (id: string) => (node: HTMLElement) => () => void;
		handleLabel: (entry: PackedItem<T>) => string;
		oncarrystart: (event: PointerEvent, id: string) => void;
		oncarrymove: (event: PointerEvent) => void;
		oncarryend: (event: PointerEvent, commit: boolean) => void;
		onhandlekey: (event: KeyboardEvent, id: string) => void;
		onhandleblur: (id: string) => void;
		onresizestart: (event: PointerEvent, entry: PackedItem<T>) => void;
		onresizemove: (event: PointerEvent) => void;
		onresizeend: (event: PointerEvent, commit: boolean) => void;
		oncornerkey: (event: KeyboardEvent, id: string) => void;
		onhide?: (item: T) => void;
		onedit?: (item: T) => void;
	}

	let {
		domIds,
		byId,
		tracks,
		across,
		emptyRows,
		lastRow,
		label,
		helpId,
		tapeLook,
		entering,
		landingId,
		carriedId,
		resizingId,
		dropMark,
		resizeGhost,
		boardEl = $bindable(null),
		widget,
		track,
		handleLabel,
		oncarrystart,
		oncarrymove,
		oncarryend,
		onhandlekey,
		onhandleblur,
		onresizestart,
		onresizemove,
		onresizeend,
		oncornerkey,
		onhide,
		onedit
	}: Props = $props();
</script>

<div class="dn-board-mat" data-entering={entering || undefined}>
	<div class="dn-board-guides dn-decor" aria-hidden="true">
		{#each { length: tracks } as _, column (column)}
			<i></i>
		{/each}
	</div>
	<div class="dn-board" data-arranging bind:this={boardEl} role="list" aria-label={label}>
		{#each domIds as id (id)}
			{@const entry = byId.get(id)}
			{#if entry}
				{@const item = entry.item}
				{@const editable = Boolean(item.editableCustom && onedit)}
				<div
					class="dn-widget-slot dn-board-slip"
					class:is-landing={landingId === id}
					class:is-carried={carriedId === id}
					role="listitem"
					data-row={item.row ?? 0}
					data-look={entry.look}
					data-unavailable={item.available ? undefined : ''}
					data-discs={(editable ? 1 : 0) + (onhide ? 1 : 0)}
					style:grid-column="{entry.col + 1} / span {entry.span}"
					style:grid-row={entry.displayRow + 1}
					style:--dn-i={entry.index}
					{@attach track(id)}
				>
					<span class="dn-board-slot-name" aria-hidden="true">{item.title}</span>
					<button
						type="button"
						class="dn-board-tape"
						data-board-handle
						aria-roledescription="movable widget"
						aria-label={handleLabel(entry)}
						aria-describedby={helpId}
						onpointerdown={(event) => oncarrystart(event, id)}
						onpointermove={oncarrymove}
						onpointerup={(event) => oncarryend(event, true)}
						onpointercancel={(event) => oncarryend(event, false)}
						onlostpointercapture={(event) => oncarryend(event, false)}
						onkeydown={(event) => onhandlekey(event, id)}
						onfocusout={() => onhandleblur(id)}
					>
						<Tape look={tapeLook} class="min-w-0 max-w-full">
							<span class="dn-board-tape-text">
								<span class="dn-board-tape-name">{item.title}</span>
								<span class="dn-board-tape-size">{tapeSize(item)}</span>
							</span>
						</Tape>
					</button>
					{#if item.tapeNote}
						<span class="dn-board-note">
							<Tape look="warn" size="sm">{item.tapeNote}</Tape>
						</span>
					{/if}
					{#if editable}
						<button
							type="button"
							class="dn-board-disc"
							data-kind="edit"
							aria-label="Edit {item.title}"
							onclick={() => onedit?.(item)}
						>
							<span><Pencil class="size-4" aria-hidden="true" /></span>
						</button>
					{/if}
					{#if onhide}
						<button
							type="button"
							class="dn-board-disc"
							data-kind="hide"
							aria-label="Hide {item.title}"
							onclick={() => onhide(item)}
						>
							<span><X class="size-4" aria-hidden="true" /></span>
						</button>
					{/if}
					{#if canResize(item, 'desktop')}
						<button
							type="button"
							class="dn-board-corner"
							data-active={resizingId === id || undefined}
							aria-label="Resize {item.title}. Now {sizeWords(item)}. Arrow keys change the size."
							onpointerdown={(event) => onresizestart(event, entry)}
							onpointermove={onresizemove}
							onpointerup={(event) => onresizeend(event, true)}
							onpointercancel={(event) => onresizeend(event, false)}
							onlostpointercapture={(event) => onresizeend(event, false)}
							onkeydown={(event) => oncornerkey(event, id)}
						>
							<span class="dn-board-ear" aria-hidden="true"></span>
						</button>
					{/if}
					{#if item.available}
						<div class="dn-widget-body" inert>
							{@render widget({
								item,
								look: entry.look,
								perRow: perRowFor(across, entry.span, tracks),
								arranging: true
							})}
						</div>
					{:else}
						<p class="dn-board-unavailable">
							<span class="dn-board-unavailable__name">{item.title}</span>
							{#if item.unavailableReason}
								<span class="text-muted">
									{item.unavailableReason}{#if item.unavailableFix}&nbsp;-&nbsp;<a
											class="text-primary underline"
											href={item.unavailableFix.href}
										>
											{item.unavailableFix.label}
										</a>{/if}
								</span>
							{/if}
						</p>
					{/if}
				</div>
			{/if}
		{/each}
		{#each emptyRows as row (row)}
			<div
				class="dn-board-empty-row"
				data-row={row}
				aria-hidden="true"
				style:grid-row={row + 1}
			></div>
		{/each}
		<div class="dn-board-open-row" aria-hidden="true" style:grid-row={lastRow + 2}>New row</div>
	</div>
	{#if dropMark?.kind === 'insert-row'}
		<div
			class="dn-board-insert"
			aria-hidden="true"
			style:left="{dropMark.barLeft}px"
			style:top="{dropMark.top}px"
			style:width="{dropMark.barWidth}px"
		>
			<span
				class="dn-board-insert-foot"
				style:left="{dropMark.left - dropMark.barLeft}px"
				style:width="{dropMark.width}px"
			></span>
			<span class="dn-board-insert-pill"><Tape look="acid" size="sm">Insert row</Tape></span>
		</div>
	{:else if dropMark}
		<div
			class="dn-board-footprint"
			aria-hidden="true"
			style:left="{dropMark.left}px"
			style:top="{dropMark.top}px"
			style:width="{dropMark.width}px"
			style:height="{dropMark.height}px"
		></div>
	{/if}
	{#if resizeGhost}
		<div
			class="dn-board-resize-ghost"
			aria-hidden="true"
			data-give={resizeGhost.give || undefined}
			style:left="{resizeGhost.left}px"
			style:top="{resizeGhost.top}px"
			style:width="{resizeGhost.width}px"
			style:height="{resizeGhost.height}px"
		>
			<span class="dn-board-readout">
				<Tape look={resizeGhost.limit ? 'inverse' : 'acid'}>{resizeGhost.readout}</Tape>
			</span>
		</div>
	{/if}
</div>
