<!--
	A labelled number input with an optional unit. `bare` drops the visible
	label, help and error wrapper (keeping `label` as `aria-label`) for inline
	controls inside rows or `ToggleRow reserveControl`. Backspacing to an empty
	string stays clean mid-edit without coercing to `0` or `NaN`.
-->
<script lang="ts" generics="T extends number | null = number">
	import type { HTMLInputAttributes } from 'svelte/elements';
	import Field from './Field.svelte';

	interface Props {
		label: string;
		value: T;
		help?: string;
		error?: string | null;
		min?: number;
		max?: number;
		step?: number;
		/** Shown after the number, e.g. "hrs". */
		unit?: string;
		placeholder?: string;
		disabled?: boolean;
		/** No visible label, help or error line: just the number input. */
		bare?: boolean;
		/** Emit `null` when cleared instead of holding the prior number until blur. */
		nullable?: boolean;
		size?: 'sm' | 'md';
		/** Layout only: width, margin, flex. */
		class?: string;
	}

	let {
		label,
		value = $bindable(),
		help,
		error,
		min,
		max,
		step = 1,
		unit,
		placeholder,
		disabled = false,
		bare = false,
		nullable = false,
		size = 'md',
		class: className = ''
	}: Props = $props();

	const sizes = { sm: 'input input-sm', md: 'input' };

	function formatValue(current: T): string {
		return typeof current === 'number' && Number.isFinite(current) ? String(current) : '';
	}

	let focused = $state(false);
	let draft = $state('');
	const displayValue = $derived(focused ? draft : formatValue(value));

	function handleFocus() {
		focused = true;
		draft = formatValue(value);
	}

	function handleInput(event: Event) {
		const raw = (event.currentTarget as HTMLInputElement).value;
		draft = raw;
		if (raw.trim() === '') {
			if (nullable) value = null as T;
			return;
		}
		const parsed = Number(raw);
		if (Number.isFinite(parsed)) {
			value = parsed as T;
		}
	}

	function handleBlur() {
		focused = false;
		if (draft.trim() === '' && !nullable) {
			draft = formatValue(value);
		}
	}
</script>

{#snippet box(
	control: Pick<HTMLInputAttributes, 'id' | 'aria-label' | 'aria-describedby' | 'aria-invalid'>
)}
	<div class="{sizes[size]} w-full {error ? 'input-error' : ''} {className}">
		<input
			{...control}
			type="number"
			class="grow"
			{min}
			{max}
			{step}
			{placeholder}
			{disabled}
			value={displayValue}
			onfocus={handleFocus}
			oninput={handleInput}
			onblur={handleBlur}
		/>
		{#if unit}
			<span class="label">{unit}</span>
		{/if}
	</div>
{/snippet}

{#if bare}
	{@render box({ 'aria-label': label, 'aria-invalid': error ? true : undefined })}
{:else}
	<Field {label} {help} {error}>
		{#snippet children(control)}
			{@render box(control)}
		{/snippet}
	</Field>
{/if}
