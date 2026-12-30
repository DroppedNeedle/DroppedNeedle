<!--
	A labelled dropdown over a list of options.
	Replaces the hand-written `select select-bordered` blocks.
	`bare` drops the visible label (it stays the accessible name), for a
	small dropdown inside a table row or a toolbar. Options that name a
	`group` are listed under that group's heading, in the order given.
-->
<script lang="ts" generics="T extends string">
	import type { HTMLSelectAttributes } from 'svelte/elements';
	import { readonlyMap } from '$lib/utils/collections';
	import Field from './Field.svelte';

	interface Option {
		value: T;
		label: string;
		disabled?: boolean;
		/** A heading the option is listed under. */
		group?: string;
	}

	interface Props {
		label: string;
		value: T;
		options: Option[];
		help?: string;
		error?: string | null;
		disabled?: boolean;
		/** No visible label, help or error line: just the dropdown. */
		bare?: boolean;
		size?: 'sm' | 'md';
		/** Extra classes on the dropdown, e.g. a minimum width for a bare one. */
		class?: string;
		onchange?: (value: T) => void;
		ref?: HTMLSelectElement | null;
	}

	let {
		label,
		value = $bindable(),
		options,
		help,
		error,
		disabled = false,
		bare = false,
		size = 'md',
		class: className = '',
		onchange,
		ref = $bindable(null)
	}: Props = $props();

	type SelectEntry =
		{ kind: 'option'; option: Option } | { kind: 'group'; label: string; options: Option[] };

	const hasWidth = $derived(/(?:^|\s)w-/.test(className));

	const entries = $derived.by((): SelectEntry[] => {
		const out: SelectEntry[] = [];
		const seenGroups = readonlyMap<string, Option[]>();
		for (const option of options) {
			if (option.group === undefined) {
				out.push({ kind: 'option', option });
			} else {
				let list = seenGroups.get(option.group);
				if (!list) {
					list = [];
					seenGroups.set(option.group, list);
					out.push({ kind: 'group', label: option.group, options: list });
				}
				list.push(option);
			}
		}
		return out;
	});
</script>

{#snippet dropdown(
	control: Pick<HTMLSelectAttributes, 'id' | 'aria-label' | 'aria-describedby' | 'aria-invalid'>
)}
	<select
		{...control}
		class={[
			'select',
			!hasWidth && (bare ? 'w-auto' : 'w-full'),
			size === 'sm' && 'select-sm',
			error && 'select-error',
			className
		]}
		{disabled}
		bind:value
		onchange={(event) => onchange?.(event.currentTarget.value as T)}
		bind:this={ref}
	>
		{#each entries as entry (entry.kind === 'group' ? `group:${entry.label}` : `opt:${entry.option.value}`)}
			{#if entry.kind === 'group'}
				<optgroup label={entry.label}>
					{#each entry.options as option (option.value)}
						<option value={option.value} disabled={option.disabled}>{option.label}</option>
					{/each}
				</optgroup>
			{:else}
				<option value={entry.option.value} disabled={entry.option.disabled}>
					{entry.option.label}
				</option>
			{/if}
		{/each}
	</select>
{/snippet}

{#if bare}
	{@render dropdown({ 'aria-label': label })}
{:else}
	<Field {label} {help} {error}>
		{#snippet children(control)}
			{@render dropdown(control)}
		{/snippet}
	</Field>
{/if}
