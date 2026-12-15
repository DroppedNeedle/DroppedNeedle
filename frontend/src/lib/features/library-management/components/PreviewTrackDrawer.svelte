<script lang="ts">
	import { ArrowRight, ChevronDown, TriangleAlert, X } from 'lucide-svelte';

	import type { LibraryManagementPlanItem } from '$lib/features/library-management/queries/types';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import {
		isTagLayoutOnlyChange,
		managementAudioFormat,
		managementPlanTitle,
		managementReasonLabel,
		TAG_LAYOUT_ONLY_NOTE
	} from './LibraryManagementDisplay';
	import Card from '$lib/ui/Card.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import SideDrawer from '$lib/ui/SideDrawer.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';

	interface Props {
		open: boolean;
		albumTitle: string;
		item: LibraryManagementPlanItem | null;
		onclose: () => void;
	}

	let { open = $bindable(false), albumTitle, item, onclose }: Props = $props();

	interface FieldMutation {
		name: string;
		operation: string;
		before: unknown;
		after: unknown;
	}

	interface SidecarMove {
		source_relative_path?: string;
		destination_relative_path?: string;
	}

	function fieldLabel(name: string): string {
		return name
			.split('_')
			.map((part) => (part === 'id' ? 'ID' : part.charAt(0).toUpperCase() + part.slice(1)))
			.join(' ')
			.replace('Musicbrainz', 'MusicBrainz')
			.replace('Isrc', 'ISRC');
	}

	function formatTagValue(value: unknown): string {
		if (value === null || value === undefined) return 'Empty';
		if (Array.isArray(value)) return value.length ? value.map(String).join(', ') : 'Empty';
		return String(value);
	}

	const title = $derived(item ? managementPlanTitle(item) : 'Track changes');
	const format = $derived(item ? managementAudioFormat(item) : null);
	const mutations = $derived.by((): FieldMutation[] => {
		const raw = item?.diff?.field_mutations;
		return Array.isArray(raw) ? (raw as FieldMutation[]) : [];
	});
	const layoutOnly = $derived(item ? isTagLayoutOnlyChange(item) : false);
	const sidecars = $derived.by((): SidecarMove[] => {
		const raw = item?.diff?.sidecars;
		return Array.isArray(raw) ? (raw as SidecarMove[]) : [];
	});
	const warnings = $derived.by((): string[] => {
		const raw = item?.capability?.warnings;
		return Array.isArray(raw) ? raw.map(String) : [];
	});
	const artworkActions = $derived.by((): string[] => {
		const actions: string[] = [];
		const removedGenerated = Array.isArray(item?.diff?.removed_generated)
			? (item.diff.removed_generated as Array<{ kind?: string; relative_path?: string }>)
			: [];
		const replacesExternal = removedGenerated.some((entry) => entry.kind === 'artwork');
		for (const choice of item?.artwork_choices ?? []) {
			const outputKind = typeof choice.output_kind === 'string' ? choice.output_kind : null;
			const destPath =
				typeof choice.destination_relative_path === 'string' && choice.destination_relative_path
					? choice.destination_relative_path
					: null;
			if (outputKind === 'embedded_art') {
				actions.push('Embed cover art in audio file');
			} else if (outputKind === 'external_art') {
				const verb = replacesExternal ? 'Replace folder cover' : 'Save folder cover';
				actions.push(destPath ? `${verb} (${destPath})` : `${verb} image`);
			} else if (outputKind) {
				actions.push(outputKind.replaceAll('_', ' '));
			}
		}
		if (actions.length === 0 && item?.diff?.artwork_changed) {
			actions.push('Update embedded cover art');
		}
		return actions;
	});
	const drawerBottom = $derived(
		playerStore.isPlayerVisible
			? 'calc(var(--ms-bottom-nav-offset, 0px) + var(--ms-player-clearance, var(--ms-player-height, 0px)) + 0.5rem)'
			: 'calc(var(--ms-bottom-nav-offset, 0px) + 0.75rem)'
	);
	const pathChanged = $derived(
		Boolean(
			item?.source_relative_path &&
			item?.destination_relative_path &&
			item.source_relative_path !== item.destination_relative_path
		)
	);
</script>

<SideDrawer
	bind:open
	label="Track changes for {title}"
	closeLabel="Close track changes"
	bottom={drawerBottom}
	{onclose}
>
	<div class="flex h-full flex-col">
		<header class="flex items-start justify-between gap-3 border-b border-base-content/10 p-4">
			<div class="min-w-0">
				<h2 class="truncate font-display text-lg uppercase text-title">{title}</h2>
				<p class="truncate text-xs text-muted">
					{albumTitle}{#if format}
						· {format.toUpperCase()}
					{/if}
				</p>
			</div>
			<IconButton icon={X} label="Close track changes" size="sm" onclick={onclose} />
		</header>

		<div class="flex-1 space-y-4 overflow-y-auto p-4 text-sm">
			{#if item}
				{#if item.reason?.message || item.reason_code}
					<Card variant="bordered" padding="sm" class="border-warning/40 bg-warning/5">
						<div class="flex items-start gap-2">
							<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
							<div class="min-w-0">
								<p class="font-medium break-words text-title [overflow-wrap:anywhere]">
									{item.reason?.message ??
										(item.reason_code
											? managementReasonLabel(item.reason_code)
											: 'Needs attention')}
								</p>
								{#if item.reason?.action}
									<p class="mt-0.5 text-xs break-words text-muted [overflow-wrap:anywhere]">
										{item.reason.action}
									</p>
								{/if}
							</div>
						</div>
					</Card>
				{/if}

				{#if warnings.length > 0}
					<Card variant="bordered" padding="sm" class="border-warning/40 bg-warning/5">
						<p class="font-mono text-xs font-semibold uppercase text-warning">Warnings</p>
						<ul class="mt-1.5 list-disc space-y-1 pl-4 text-xs text-base-content/85">
							{#each warnings as warning, idx (`${idx}:${warning}`)}
								<li>{warning}</li>
							{/each}
						</ul>
					</Card>
				{/if}

				<section class="space-y-1.5">
					<h3 class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
						File path
					</h3>
					<Card variant="bordered" padding="sm">
						<p class="break-all font-mono text-xs text-muted">
							{item.source_relative_path ?? 'Current file'}
						</p>
						{#if pathChanged}
							<div class="mt-1.5 flex items-start gap-1.5 font-mono text-xs text-title">
								<ArrowRight class="mt-0.5 size-3.5 shrink-0 text-muted" aria-hidden="true" />
								<span class="break-all">{item.destination_relative_path}</span>
							</div>
						{:else}
							<p class="mt-1 text-xs text-muted">Path unchanged</p>
						{/if}
					</Card>
				</section>

				<section class="space-y-1.5">
					<h3 class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
						{layoutOnly ? 'Tag changes' : `Tag changes (${mutations.length})`}
					</h3>
					{#if mutations.length > 0}
						<Card variant="bordered" padding="none">
							<ul class="divide-y divide-base-content/10">
								{#each mutations as mutation, idx (`${mutation.name}-${idx}`)}
									{@const isCleared =
										mutation.operation === 'clear' || mutation.operation === 'remove'}
									{@const isAdded =
										!isCleared &&
										(mutation.operation === 'add' ||
											mutation.before === null ||
											mutation.before === undefined)}
									<li class="space-y-1 px-3 py-2.5">
										<div class="flex items-center justify-between gap-2">
											<span class="font-medium text-title">{fieldLabel(mutation.name)}</span>
											<StatusChip
												size="xs"
												tone={isCleared ? 'warning' : isAdded ? 'success' : 'info'}
											>
												{isCleared ? 'Cleared' : isAdded ? 'Added' : 'Updated'}
											</StatusChip>
										</div>
										{#if mutation.before !== null && mutation.before !== undefined}
											<p class="break-words font-mono text-xs text-muted">
												Before: {formatTagValue(mutation.before)}
											</p>
										{/if}
										{#if !isCleared}
											<p class="break-words font-mono text-xs text-title">
												After: {formatTagValue(mutation.after)}
											</p>
										{/if}
									</li>
								{/each}
							</ul>
						</Card>
					{:else}
						<p class="text-xs text-muted">
							{layoutOnly ? TAG_LAYOUT_ONLY_NOTE : 'No tag changes for this file.'}
						</p>
					{/if}
				</section>

				{#if artworkActions.length > 0}
					<section class="space-y-1.5">
						<h3 class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
							Cover art
						</h3>
						<Card variant="bordered" padding="sm">
							<ul class="space-y-1 text-xs">
								{#each artworkActions as action, idx (`${idx}:${action}`)}
									<li>{action}</li>
								{/each}
							</ul>
						</Card>
					</section>
				{/if}

				{#if sidecars.length > 0}
					<section class="space-y-1.5">
						<h3 class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
							Sidecar files ({sidecars.length})
						</h3>
						<Card variant="bordered" padding="sm">
							<ul class="space-y-1.5 font-mono text-xs">
								{#each sidecars as sidecar, idx (`${idx}:${sidecar.source_relative_path}`)}
									<li class="break-all">
										<span class="text-muted">{sidecar.source_relative_path ?? 'Sidecar'}</span>
										{#if sidecar.destination_relative_path}
											<ArrowRight class="mx-1 inline size-3 text-muted" aria-hidden="true" />
											<span>{sidecar.destination_relative_path}</span>
										{/if}
									</li>
								{/each}
							</ul>
						</Card>
					</section>
				{/if}

				<details class="group rounded-box border border-base-content/10">
					<summary
						class="flex cursor-pointer list-none items-center justify-between px-3 py-2 text-xs font-medium text-muted"
					>
						<span>Technical details</span>
						<ChevronDown
							class="size-3.5 transition-transform group-open:rotate-180"
							aria-hidden="true"
						/>
					</summary>
					<div
						class="space-y-1 border-t border-base-content/10 px-3 py-2 font-mono text-xs text-muted"
					>
						{#if item.local_track_id}
							<p>Track ID: {item.local_track_id}</p>
						{/if}
						{#if item.source_root_id}
							<p>Source folder ID: {item.source_root_id}</p>
						{/if}
						{#if item.destination_root_id && item.destination_root_id !== item.source_root_id}
							<p>Destination folder ID: {item.destination_root_id}</p>
						{/if}
						{#if item.will_fetch_on_apply.length > 0}
							<p>Fetched when organizing: {item.will_fetch_on_apply.join(', ')}</p>
						{/if}
					</div>
				</details>
			{/if}
		</div>
	</div>
</SideDrawer>
