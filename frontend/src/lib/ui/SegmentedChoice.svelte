<!--
	One choice from two or three short options, shown side by side as one
	small control. A radio group underneath: one tab stop, arrow keys move,
	`label` is the group's accessible name. `look="caps"` sets the options
	in mono capitals, a size up, for a page header. `size="sm"` makes the
	group as tall as a `Button size="sm"` beside it in a toolbar. On a phone
	or a touch screen each option is 44px tall, and when a toolbar stretches
	the group the options share its width evenly. An option may be
	`disabled` on its own, with its reason as `title` (its tooltip).
-->
<script lang="ts" generics="T extends string">
	interface Option {
		value: T;
		label: string;
		/** This option alone cannot be chosen. */
		disabled?: boolean;
		/** Why, as the option's tooltip. */
		title?: string;
	}

	interface Props {
		label: string;
		options: Option[];
		value: T;
		disabled?: boolean;
		look?: 'plain' | 'caps';
		/** `sm` matches a small button's height beside it; `xs` is the compact default. */
		size?: 'xs' | 'sm';
		onchange?: (value: T) => void;
	}

	let {
		label,
		options,
		value = $bindable(),
		disabled = false,
		look = 'plain',
		size = 'xs',
		onchange
	}: Props = $props();

	const name = $props.id();

	const group = $derived(
		`${look === 'caps' ? 'gap-0.5 rounded-md p-[3px]' : 'rounded-field p-px'} ${size === 'sm' ? 'min-h-[calc(var(--size-field)*8)]' : ''}`
	);
	const option = $derived(
		look === 'caps'
			? 'rounded px-3 py-1.5 font-mono text-[0.6875rem] font-bold uppercase tracking-[0.14em]'
			: 'rounded-field px-2.5 py-0.5 text-xs font-medium'
	);

	function choose(next: T) {
		value = next;
		onchange?.(next);
	}
</script>

<div
	role="radiogroup"
	aria-label={label}
	class="inline-flex shrink-0 border border-line {group} {disabled ? 'opacity-60' : ''}"
>
	{#each options as each (each.value)}
		{@const off = disabled || Boolean(each.disabled)}
		<label
			title={each.title}
			class="{option} inline-flex items-center justify-center whitespace-nowrap transition-colors max-sm:min-h-11 max-sm:flex-1 pointer-coarse:min-h-11 duration-150 has-[:focus-visible]:outline-2 has-[:focus-visible]:outline-focus {value ===
			each.value
				? 'bg-primary text-primary-content'
				: off
					? 'text-muted line-through decoration-1'
					: 'text-muted hover:text-title'} {off ? 'cursor-not-allowed' : 'cursor-pointer'}"
		>
			<input
				class="sr-only"
				type="radio"
				{name}
				value={each.value}
				checked={value === each.value}
				disabled={off}
				onchange={() => choose(each.value)}
			/>
			{each.label}
		</label>
	{/each}
</div>
