<!--
	One on/off setting: a label and optional description on the left, the
	switch on the right, all of it one click target.
	Replaces the hand-written `<input type="checkbox" class="toggle">` rows.
	`bare` shows only the switch (the label stays its accessible name), for a
	switch inside a table row. `leading` puts the switch before its label, as
	wide as the two need, for a switch inside a slim row.
	In the default row layout (not `bare` or `leading`), `control` places a
	dependent inline control (such as a small select) under the label and after
	the switch in focus order without moving the switch; `reserveControl` keeps
	its vertical space when empty so toggling it does not shift rows below.
-->
<script lang="ts">
	import type { Snippet } from 'svelte';

	interface Props {
		label: string;
		description?: string;
		checked: boolean;
		disabled?: boolean;
		/** Just the switch, no visible label or description. */
		bare?: boolean;
		/** The switch first, then the label, not stretched across the row. */
		leading?: boolean;
		/** A dependent control under the label (default row layout only; ignored by `bare` and `leading`). */
		control?: Snippet;
		/** Keeps vertical space for a small control when absent or empty (default row layout only). */
		reserveControl?: boolean;
	}

	let {
		label,
		description,
		checked = $bindable(false),
		disabled = false,
		bare = false,
		leading = false,
		control,
		reserveControl = false
	}: Props = $props();

	const id = $props.id();
</script>

{#if bare}
	<label
		class="dn-toggle-bare inline-flex shrink-0 items-center justify-center {disabled
			? ''
			: 'cursor-pointer'}"
	>
		<input
			type="checkbox"
			class="toggle toggle-sm toggle-primary shrink-0"
			aria-label={label}
			title={label}
			{disabled}
			bind:checked
		/>
	</label>
{:else if leading}
	<label
		class="dn-toggle-leading inline-flex shrink-0 items-center gap-2 text-sm font-medium {disabled
			? ''
			: 'cursor-pointer'}"
	>
		<input
			type="checkbox"
			class="toggle toggle-sm toggle-primary shrink-0"
			{disabled}
			bind:checked
		/>
		{label}
	</label>
{:else}
	<div class="dn-toggle-row grid w-full grid-cols-[minmax(0,1fr)_auto] items-start gap-x-3">
		<div class="col-start-1 row-start-1 min-w-0">
			<label for={id} class="block text-sm font-medium {disabled ? '' : 'cursor-pointer'}">
				{label}
			</label>
			{#if description}
				<p id="{id}-description" class="mt-0.5 text-sm text-muted">{description}</p>
			{/if}
		</div>
		<label
			for={id}
			class="dn-toggle-bare col-start-2 row-start-1 inline-flex shrink-0 items-center justify-center {disabled
				? ''
				: 'cursor-pointer'}"
		>
			<input
				{id}
				type="checkbox"
				class="toggle toggle-sm toggle-primary shrink-0"
				aria-describedby={description ? `${id}-description` : undefined}
				{disabled}
				bind:checked
			/>
		</label>
		{#if control || reserveControl}
			<div
				class="dn-toggle-row__control col-start-1 row-start-2"
				class:dn-toggle-row__control--reserved={reserveControl}
			>
				{@render control?.()}
			</div>
		{/if}
	</div>
{/if}

<style>
	.dn-toggle-row__control {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
		margin-top: 0.5rem;
	}
	.dn-toggle-row__control--reserved {
		min-height: calc(var(--size-field, 0.25rem) * 8);
	}
	.dn-toggle-row__control:not(.dn-toggle-row__control--reserved):not(:has(*)) {
		display: none;
	}
	.dn-toggle-row__control :global(.select) {
		max-width: 100%;
	}
</style>
