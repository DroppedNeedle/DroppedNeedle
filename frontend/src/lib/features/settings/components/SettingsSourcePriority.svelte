<!--
	The order sources are tried in. Moving one is an edit like any other and
	waits for Save.
-->
<script lang="ts">
	import { ChevronDown, ChevronUp, GripVertical, Puzzle, Rss } from 'lucide-svelte';
	import DeezerIcon from '$lib/media/icons/DeezerIcon.svelte';
	import NzbgetIcon from '$lib/media/icons/NzbgetIcon.svelte';
	import SabnzbdIcon from '$lib/media/icons/SabnzbdIcon.svelte';
	import SlskdIcon from '$lib/media/icons/SlskdIcon.svelte';

	import {
		getNzbgetConfigQuery,
		getSabnzbdConfigQuery,
		getSourcePriorityQuery,
		createSaveSourcePriorityMutation
	} from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
	import { getPluginSourcesQuery } from '$lib/features/settings/queries/plugins/PluginSourceQueries.svelte';
	import type { KitIcon } from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

	const priorityQuery = getSourcePriorityQuery();
	const reorder = createSaveSourcePriorityMutation();
	const sourcesQuery = getPluginSourcesQuery();
	const sabnzbdQuery = getSabnzbdConfigQuery();
	const nzbgetQuery = getNzbgetConfigQuery();

	const sabnzbdActive = $derived(
		sabnzbdQuery.data?.enabled === true &&
			Boolean(sabnzbdQuery.data?.url) &&
			Boolean(sabnzbdQuery.data?.api_key)
	);
	const nzbgetActive = $derived(
		nzbgetQuery.data?.enabled === true && Boolean(nzbgetQuery.data?.url)
	);

	// The client that receives new Usenet jobs: SABnzbd when it is
	// configured and enabled, NZBGet when it is.
	const usenetClient = $derived(sabnzbdActive ? 'SABnzbd' : nzbgetActive ? 'NZBGet' : '');

	const META: Record<string, { label: string; sub: string; icon: KitIcon }> = {
		soulseek: { label: 'Soulseek', sub: 'slskd', icon: SlskdIcon },
		deezer: { label: 'Deezer', sub: 'Deemix', icon: DeezerIcon }
	};

	const pluginLabels = $derived(
		Object.fromEntries(
			(sourcesQuery.data?.sources ?? []).map((source) => [
				source.key,
				source.display_name || source.key
			])
		)
	);
	const BUILT_IN = ['soulseek', 'usenet', 'deezer'];

	const knownKeys = $derived([
		...BUILT_IN,
		...(sourcesQuery.data?.sources ?? []).map((source) => source.key)
	]);
	// Saved order wins; newly installed plugin keys append, and keys from removed
	// plugins stay visible (marked) so the saved order never silently reorders.
	const section = createSettingsSection<{ order: string[] }>(
		{
			get data() {
				const saved = priorityQuery.data?.order;
				if (!priorityQuery.data) return undefined;
				const base = saved ?? knownKeys;
				return { order: [...base, ...knownKeys.filter((key) => !base.includes(key))] };
			},
			get isPending() {
				return priorityQuery.isPending;
			},
			get isError() {
				return priorityQuery.isError;
			},
			get error() {
				return priorityQuery.error;
			},
			refetch: () => priorityQuery.refetch()
		},
		{
			mutateAsync: async (form) => {
				const roster = sourcesQuery.data?.sources;
				await reorder.mutateAsync(
					roster
						? form.order.filter(
								(key) => BUILT_IN.includes(key) || roster.some((source) => source.key === key)
							)
						: form.order
				);
				return form;
			},
			get isPending() {
				return reorder.isPending;
			}
		}
	);

	function metaFor(source: string): {
		label: string;
		sub: string;
		icon: KitIcon;
		missing: boolean;
	} {
		if (source === 'usenet')
			return {
				label: 'Usenet',
				sub: usenetClient,
				icon: sabnzbdActive ? SabnzbdIcon : nzbgetActive ? NzbgetIcon : Rss,
				missing: false
			};
		const base = META[source];
		if (base) return { ...base, missing: false };
		if (pluginLabels[source])
			return { label: pluginLabels[source], sub: 'Plugin', icon: Puzzle, missing: false };
		return { label: source, sub: 'Removed', icon: Puzzle, missing: true };
	}

	let dragSource = $state<string | null>(null);

	function move(order: string[], index: number, delta: number) {
		const target = index + delta;
		if (target < 0 || target >= order.length) return;
		[order[index], order[target]] = [order[target], order[index]];
	}

	function onDrop(order: string[], targetIndex: number) {
		if (!dragSource) return;
		const next = order;
		const from = next.indexOf(dragSource);
		if (from === -1 || from === targetIndex) {
			dragSource = null;
			return;
		}
		next.splice(targetIndex, 0, next.splice(from, 1)[0]);
		dragSource = null;
	}
</script>

<QueryBoundary query={section} what="the source order">
	{#snippet children(draft)}
		{@const order = draft.order}
		<p class="text-sm text-muted">
			The top source that is on is tried first; the next is the fallback. Drag, or use the arrows.
		</p>
		<ul class="space-y-2">
			{#each order as source, index (source)}
				{@const meta = metaFor(source)}
				{@const Icon = meta.icon}
				<li
					class="flex items-center gap-2 rounded-box border border-line bg-base-100 p-2.5 sm:gap-3"
					ondragover={(e) => e.preventDefault()}
					ondrop={() => onDrop(order, index)}
					role="listitem"
				>
					<button
						type="button"
						class="inline-grid cursor-grab place-items-center text-muted hover:text-base-content [@media(pointer:coarse)]:size-11"
						aria-label={`Reorder ${meta.label}`}
						draggable="true"
						ondragstart={() => (dragSource = source)}
						ondragend={() => (dragSource = null)}
						onkeydown={(e) => {
							if (e.key === 'ArrowUp') {
								e.preventDefault();
								move(order, index, -1);
							} else if (e.key === 'ArrowDown') {
								e.preventDefault();
								move(order, index, 1);
							}
						}}
					>
						<GripVertical class="size-4" aria-hidden="true" />
					</button>
					<span
						class="hidden size-8 shrink-0 place-items-center rounded-lg bg-base-300/60 text-muted sm:grid"
					>
						<Icon class="size-4" aria-hidden="true" />
					</span>
					<span class="badge badge-ghost badge-sm tabular-nums">{index + 1}</span>
					<span class="min-w-0 flex-1">
						<span class="font-medium {meta.missing ? 'text-muted' : ''}">{meta.label}</span>
						{#if meta.sub}<span class="text-sm text-muted"> · {meta.sub}</span>{/if}
					</span>
					<div class="flex items-center gap-1">
						<IconButton
							label={`Move ${meta.label} up`}
							icon={ChevronUp}
							size="xs"
							shape="square"
							class="[@media(pointer:coarse)]:size-11"
							disabled={index === 0}
							onclick={() => move(order, index, -1)}
						/>
						<IconButton
							label={`Move ${meta.label} down`}
							icon={ChevronDown}
							size="xs"
							shape="square"
							class="[@media(pointer:coarse)]:size-11"
							disabled={index === order.length - 1}
							onclick={() => move(order, index, 1)}
						/>
					</div>
				</li>
			{/each}
		</ul>
		<SaveBar {...section.bar} />
	{/snippet}
</QueryBoundary>
