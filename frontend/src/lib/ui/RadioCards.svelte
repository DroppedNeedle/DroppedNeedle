<!--
	One choice from a few, each a card with a radio, a label (with an optional
	leading `icon`) and an optional line under it, all of it one click target.
	`label` names the group for screen readers. `class` is for layout only,
	such as the grid's columns.
-->
<script lang="ts" generics="T extends string">
	import type { KitIcon } from './Button.svelte';

	interface Option {
		value: T;
		label: string;
		description?: string;
		icon?: KitIcon;
	}

	interface Props {
		label: string;
		options: Option[];
		value: T;
		onchange?: (value: T) => void;
		class?: string;
	}

	let { label, options, value = $bindable(), onchange, class: className = '' }: Props = $props();

	const name = $props.id();

	function choose(next: T) {
		value = next;
		onchange?.(next);
	}
</script>

<fieldset class="grid gap-3 {className}">
	<legend class="sr-only">{label}</legend>
	{#each options as option (option.value)}
		{@const Icon = option.icon}
		<label
			class="flex cursor-pointer items-start gap-3 rounded-lg border p-4 transition-colors duration-150 {value ===
			option.value
				? 'border-primary bg-selected'
				: 'border-line bg-base-200 hover:border-edge'}"
		>
			<input
				class="radio radio-primary radio-sm mt-0.5"
				type="radio"
				{name}
				value={option.value}
				checked={value === option.value}
				onchange={() => choose(option.value)}
			/>
			<span>
				<span class="text-sm font-medium {Icon ? 'flex items-center gap-2' : 'block'}">
					{#if Icon}
						<Icon class="size-4 shrink-0" aria-hidden="true" />
					{/if}
					{option.label}
				</span>
				{#if option.description}
					<span class="mt-1 block text-xs text-muted">{option.description}</span>
				{/if}
			</span>
		</label>
	{/each}
</fieldset>
