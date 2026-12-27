<script lang="ts">
	import { Plus } from 'lucide-svelte';
	import type { Snippet } from 'svelte';

	import { settingsHref, type SettingsBlockId } from '$lib/features/settings/state/settingsPages';

	interface Props {
		icon: Snippet;
		label: string;
		/** Where in Settings it is connected. */
		setting: SettingsBlockId;
	}

	let { icon, label, setting }: Props = $props();
</script>

<li class="text-muted transition-colors duration-150 hover:text-base-content">
	<a
		href={settingsHref(setting)}
		class="is-drawer-close:tooltip is-drawer-close:tooltip-right"
		data-tip="Connect {label}"
		aria-label="Connect {label}"
	>
		<div class="relative">
			{@render icon()}
			<span
				class="absolute -right-1 -bottom-1 flex items-center justify-center rounded-full bg-base-300 p-0.5"
			>
				<Plus class="w-2.5 h-2.5" />
			</span>
		</div>
		<span class="is-drawer-close:hidden">{label}</span>
	</a>
</li>
