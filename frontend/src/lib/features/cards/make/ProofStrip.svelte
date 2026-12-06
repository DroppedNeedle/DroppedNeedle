<!--
	The proof's controls: the width (or the phone), the rows and the theme
	it is shown in. A width or row count the card leaves out is there but
	off, with the reason as its tooltip.
-->
<script lang="ts">
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import { BOARD_WIDTHS, type BoardWidth } from '$lib/ui/board/layout';
	import {
		PROOF_WIDTH_SHORT,
		leavesOut,
		rowsOffered,
		type ProofTheme,
		type ProofView
	} from './proof';

	interface Props {
		view: ProofView;
		/** The widths the card offers; all four when unset. */
		sizes?: readonly BoardWidth[];
		/** The row counts the card offers; all three when unset. */
		rows?: readonly number[];
	}

	let { view = $bindable(), sizes, rows }: Props = $props();

	type WidthChoice = BoardWidth | 'phone';

	const widthOptions = $derived([
		...BOARD_WIDTHS.map((width) => {
			const off = Boolean(sizes?.length) && !sizes?.includes(width);
			return {
				value: width as WidthChoice,
				label: PROOF_WIDTH_SHORT[width],
				disabled: off,
				title: off ? leavesOut(width) : undefined
			};
		}),
		{ value: 'phone' as WidthChoice, label: 'Phone' }
	]);

	const rowOptions = $derived(
		(['1', '2', '3'] as const).map((count) => {
			const off = Boolean(rows?.length) && !rows?.includes(Number(count));
			return {
				value: count,
				label: count,
				disabled: off,
				title: off && rows ? rowsOffered(rows) : undefined
			};
		})
	);

	const themeOptions: { value: ProofTheme; label: string }[] = [
		{ value: 'dark', label: 'Dark' },
		{ value: 'light', label: 'Light' },
		{ value: 'midnight', label: 'Midnight' }
	];

	function setWidth(choice: WidthChoice) {
		view = choice === 'phone' ? { ...view, phone: true } : { ...view, width: choice, phone: false };
	}
</script>

<div class="dn-proof-strip">
	<SegmentedChoice
		label="Width"
		size="sm"
		options={widthOptions}
		value={view.phone ? 'phone' : view.width}
		onchange={setWidth}
	/>
	<SegmentedChoice
		label="Rows"
		size="sm"
		options={rowOptions}
		value={String(view.rows) as '1' | '2' | '3'}
		onchange={(count) => (view = { ...view, rows: Number(count) })}
	/>
	<SegmentedChoice
		label="Proof theme"
		size="sm"
		options={themeOptions}
		value={view.theme}
		onchange={(theme) => (view = { ...view, theme })}
	/>
</div>

<style>
	.dn-proof-strip {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem 0.75rem;
	}
	@media (max-width: 639px) {
		.dn-proof-strip > :global(*) {
			flex: 1 1 100%;
		}
	}
</style>
