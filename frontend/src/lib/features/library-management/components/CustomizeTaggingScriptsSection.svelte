<!--
	Customize sheet > Tag rules > Tagging scripts card: script selector,
	Attach/Detach toggle, run-order controls, New/Duplicate buttons, and
	ScriptWorkbench editor.
-->
<script lang="ts">
	import { ArrowDown, ArrowUp, Copy, Plus } from 'lucide-svelte';

	import type { ManagementScriptSettings } from '$lib/features/library-management/queries/types';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import { createUuid } from '$lib/utils/uuid';
	import ScriptWorkbench from './ScriptWorkbench.svelte';

	interface Props {
		attachedIds: string[];
		taggingScripts: ManagementScriptSettings[];
		editingScriptId: string;
	}

	let {
		attachedIds = $bindable(),
		taggingScripts = $bindable(),
		editingScriptId = $bindable('')
	}: Props = $props();

	const currentTaggingScript = $derived(
		taggingScripts.find((script) => script.id === editingScriptId) ?? null
	);
	const taggingAttached = $derived(
		Boolean(editingScriptId && attachedIds.includes(editingScriptId))
	);

	function updateTaggingScript(
		patch: Partial<Pick<ManagementScriptSettings, 'name' | 'source'>>
	): void {
		if (!currentTaggingScript) return;
		taggingScripts = taggingScripts.map((script) =>
			script.id === currentTaggingScript.id ? { ...script, ...patch } : script
		);
	}

	function addTaggingScript(duplicate: boolean): void {
		const source =
			duplicate && currentTaggingScript ? currentTaggingScript.source : 'set title = title(title)';
		const created: ManagementScriptSettings = {
			id: createUuid(),
			name:
				duplicate && currentTaggingScript
					? `${currentTaggingScript.name} copy`
					: 'New tagging script',
			source,
			revision: '',
			preset_origin: null,
			preset_version: null
		};
		taggingScripts = [...taggingScripts, created];
		editingScriptId = created.id;
	}

	function toggleTaggingAttached(): void {
		if (!currentTaggingScript) return;
		attachedIds = attachedIds.includes(currentTaggingScript.id)
			? attachedIds.filter((id) => id !== currentTaggingScript.id)
			: [...attachedIds, currentTaggingScript.id];
	}

	function moveTaggingAttached(direction: -1 | 1): void {
		if (!editingScriptId) return;
		const ids = [...attachedIds];
		const index = ids.indexOf(editingScriptId);
		const target = index + direction;
		if (index < 0 || target < 0 || target >= ids.length) return;
		[ids[index], ids[target]] = [ids[target], ids[index]];
		attachedIds = ids;
	}
</script>

<Card as="section" variant="bordered" padding="md">
	<h3 class="text-sm font-semibold">Tagging scripts</h3>
	<p class="mt-0.5 text-xs text-muted">
		Run in order after this rule set's fields are computed. Changes metadata, never paths.
	</p>
	<div class="mt-3 space-y-3">
		<div class="flex flex-col gap-2 sm:flex-row sm:items-end">
			<div class="min-w-0 flex-1">
				<SelectField
					label="Edit tagging script"
					size="sm"
					options={taggingScripts.map((script) => ({
						value: script.id,
						label: script.name
					}))}
					bind:value={editingScriptId}
				/>
			</div>
			<div class="flex shrink-0 items-center gap-2">
				<Button variant="outline" size="sm" icon={Plus} onclick={() => addTaggingScript(false)}>
					New
				</Button>
				<Button
					variant="outline"
					size="sm"
					icon={Copy}
					disabled={!currentTaggingScript}
					onclick={() => addTaggingScript(true)}
				>
					Duplicate
				</Button>
			</div>
		</div>
		{#if currentTaggingScript}
			<div class="flex flex-wrap items-center justify-between gap-2">
				<Button
					variant="outline"
					size="xs"
					onclick={toggleTaggingAttached}
					aria-pressed={taggingAttached}
				>
					{taggingAttached ? 'Attached to this rule set' : 'Attach to this rule set'}
				</Button>
				{#if taggingAttached}
					<div class="flex items-center gap-1">
						<IconButton
							size="xs"
							shape="square"
							icon={ArrowUp}
							label="Run script earlier"
							disabled={attachedIds.indexOf(editingScriptId) === 0}
							onclick={() => moveTaggingAttached(-1)}
						/>
						<IconButton
							size="xs"
							shape="square"
							icon={ArrowDown}
							label="Run script later"
							disabled={attachedIds.indexOf(editingScriptId) === attachedIds.length - 1}
							onclick={() => moveTaggingAttached(1)}
						/>
					</div>
				{/if}
			</div>
			<TextField
				label="Tagging script name"
				error={currentTaggingScript.name.trim() ? null : 'The script needs a name.'}
				bind:value={() => currentTaggingScript.name, (name) => updateTaggingScript({ name })}
			/>
			{#key currentTaggingScript.id}
				<ScriptWorkbench
					kind="tagging"
					label="Tagging script source"
					rows={5}
					value={currentTaggingScript.source}
					oninput={(source) => updateTaggingScript({ source })}
				/>
			{/key}
		{:else}
			<p class="rounded-field border border-line bg-base-200/40 p-3 text-xs text-muted">
				No tagging scripts yet. Create one to transform tag values during organization.
			</p>
		{/if}
	</div>
</Card>
