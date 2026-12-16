<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { KitIcon } from '$lib/ui/Button.svelte';
	import type { SettingsBlockId } from '../state/settingsPages';
	import { settingsBlock } from './settingsLanding';

	type Props = {
		/** The block a link lands on; landing opens the section. */
		block: SettingsBlockId;
		title: string;
		description: string;
		icon: KitIcon;
		iconBgClass?: string;
		iconTextClass?: string;
		isOpen?: boolean;
		/** Opens the section when this turns true, e.g. a field inside was refused. */
		reveal?: boolean;
		name?: string;
		children: Snippet;
	};

	let {
		block,
		title,
		description,
		icon: Icon,
		iconBgClass = 'bg-primary/10',
		iconTextClass = 'text-primary',
		isOpen = $bindable(false),
		reveal = false,
		name = 'advanced-settings',
		children
	}: Props = $props();

	let radio = $state<HTMLInputElement>();

	$effect(() => {
		if (reveal && radio) radio.checked = true;
	});
</script>

<div
	class="collapse collapse-arrow bg-base-200 rounded-box"
	{@attach settingsBlock(block, () => {
		if (radio) radio.checked = true;
		isOpen = true;
	})}
>
	<input
		bind:this={radio}
		type="radio"
		{name}
		checked={isOpen}
		aria-label={title}
		onchange={() => (isOpen = true)}
	/>
	<div class="collapse-title">
		<div class="flex items-center gap-3">
			<div class="{iconBgClass} p-2 rounded-lg">
				<Icon class="w-5 h-5 {iconTextClass}" />
			</div>
			<div>
				<h3 class="font-semibold text-base">{title}</h3>
				<p class="text-xs text-muted">{description}</p>
			</div>
		</div>
	</div>
	<div class="collapse-content">
		{@render children()}
	</div>
</div>
