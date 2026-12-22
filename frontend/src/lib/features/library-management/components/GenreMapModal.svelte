<!--
	Modal to map one or more selected library genres onto one or more ordered
	canonical target genres (first target becomes the primary genre).
-->
<script lang="ts">
	import { ArrowDown, ArrowUp, Plus, Tags, Trash2 } from 'lucide-svelte';

	import Button from '$lib/ui/Button.svelte';
	import Input from '$lib/ui/Input.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';

	interface Props {
		open: boolean;
		sources: string[];
		initialTargets: string[];
		suggestions: string[];
		hasExistingRule?: boolean;
		onapply: (targets: string[]) => void;
		onclear?: () => void;
	}

	let {
		open = $bindable(false),
		sources,
		initialTargets,
		suggestions,
		hasExistingRule = false,
		onapply,
		onclear
	}: Props = $props();

	let targets = $state<string[]>([]);
	let inputValue = $state('');
	let wasOpen = false;

	$effect(() => {
		if (open && !wasOpen) {
			wasOpen = true;
			targets = [...initialTargets];
			inputValue = '';
		} else if (!open && wasOpen) {
			wasOpen = false;
		}
	});

	const availableSuggestions = $derived.by(() => {
		const lower = new Set(targets.map((item) => item.toLowerCase()));
		const query = inputValue.trim().toLowerCase();
		return suggestions
			.filter((name) => !lower.has(name.toLowerCase()))
			.filter((name) => !query || name.toLowerCase().includes(query))
			.slice(0, 16);
	});

	const modalTitle = $derived(
		sources.length === 1 ? `Map "${sources[0]}"` : `Map ${sources.length} genres`
	);

	function addTarget(raw: string): void {
		const parts = raw
			.split(',')
			.map((part) => part.trim())
			.filter((part) => part.length > 0);
		if (parts.length === 0) return;
		const next = [...targets];
		for (const part of parts) {
			const key = part.toLowerCase();
			if (!next.some((item) => item.toLowerCase() === key) && next.length < 10) {
				next.push(part);
			}
		}
		targets = next;
		inputValue = '';
	}

	function removeTarget(index: number): void {
		targets = targets.filter((_, idx) => idx !== index);
	}

	function moveTarget(index: number, delta: -1 | 1): void {
		const nextIndex = index + delta;
		if (nextIndex < 0 || nextIndex >= targets.length) return;
		const next = [...targets];
		[next[index], next[nextIndex]] = [next[nextIndex], next[index]];
		targets = next;
	}

	function handleKeydown(event: KeyboardEvent): void {
		if (event.key === 'Enter') {
			event.preventDefault();
			addTarget(inputValue);
		}
	}

	function handleSave(): void {
		if (inputValue.trim()) {
			addTarget(inputValue);
		}
		if (targets.length === 0) return;
		onapply([...targets]);
		open = false;
	}

	function handleClear(): void {
		onclear?.();
		open = false;
	}
</script>

<Modal
	bind:open
	size="lg"
	title={modalTitle}
	description="Choose one or more target genres in order. The first target becomes the primary genre."
	icon={Tags}
	iconTone="action"
	focusTitle
>
	<div class="space-y-4">
		{#if sources.length > 1}
			<div class="space-y-1.5">
				<p class="font-mono text-xs tracking-wider text-muted uppercase">
					Selected sources ({sources.length})
				</p>
				<div class="flex flex-wrap gap-1.5">
					{#each sources.slice(0, 12) as source (source)}
						<StatusChip tone="neutral" size="xs">{source}</StatusChip>
					{/each}
					{#if sources.length > 12}
						<StatusChip tone="neutral" size="xs">+{sources.length - 12} more</StatusChip>
					{/if}
				</div>
			</div>
		{/if}

		<div class="space-y-2">
			<div class="flex items-end gap-2">
				<div class="min-w-0 flex-1">
					<Input
						label="Add target genre"
						placeholder="Type a genre (e.g. Rock, Pop Rock)"
						bind:value={inputValue}
						onkeydown={handleKeydown}
					/>
				</div>
				<Button
					variant="outline"
					size="md"
					icon={Plus}
					disabled={!inputValue.trim() || targets.length >= 10}
					onclick={() => addTarget(inputValue)}
				>
					Add
				</Button>
			</div>

			{#if availableSuggestions.length > 0}
				<div class="space-y-1.5">
					<p class="font-mono text-xs tracking-wider text-muted uppercase">Quick pick</p>
					<div class="flex flex-wrap gap-1.5">
						{#each availableSuggestions as suggestion (suggestion)}
							<Button
								variant="outline"
								size="xs"
								disabled={targets.length >= 10}
								onclick={() => addTarget(suggestion)}
							>
								{suggestion}
							</Button>
						{/each}
					</div>
				</div>
			{/if}
		</div>

		<div class="space-y-2">
			<p class="font-mono text-xs tracking-wider text-muted uppercase">
				Target order ({targets.length} / 10)
			</p>
			{#if targets.length === 0}
				<p class="rounded-field border border-line bg-base-200 px-3 py-3 text-xs text-muted">
					Add at least one target genre above.
				</p>
			{:else}
				<ol class="divide-y divide-line rounded-field border border-line bg-base-200">
					{#each targets as target, index (target)}
						<li class="flex items-center justify-between gap-2 px-3 py-2">
							<div class="flex min-w-0 items-center gap-2">
								<span class="font-mono text-xs text-muted tabular-nums">{index + 1}.</span>
								<span class="truncate text-sm font-medium text-title">{target}</span>
								{#if index === 0}
									<StatusChip tone="info" size="xs">Primary</StatusChip>
								{/if}
							</div>
							<div class="flex shrink-0 items-center gap-1">
								<IconButton
									size="xs"
									shape="square"
									icon={ArrowUp}
									label={`Move ${target} up`}
									disabled={index === 0}
									onclick={() => moveTarget(index, -1)}
								/>
								<IconButton
									size="xs"
									shape="square"
									icon={ArrowDown}
									label={`Move ${target} down`}
									disabled={index === targets.length - 1}
									onclick={() => moveTarget(index, 1)}
								/>
								<IconButton
									variant="danger-ghost"
									size="xs"
									shape="square"
									icon={Trash2}
									label={`Remove ${target}`}
									onclick={() => removeTarget(index)}
								/>
							</div>
						</li>
					{/each}
				</ol>
			{/if}
		</div>
	</div>

	{#snippet actions()}
		<div class="flex w-full flex-wrap items-center justify-between gap-2">
			<div>
				{#if hasExistingRule && onclear}
					<Button variant="ghost" size="sm" onclick={handleClear}>Remove mapping</Button>
				{/if}
			</div>
			<div class="flex items-center gap-2">
				<Button variant="ghost" size="sm" onclick={() => (open = false)}>Cancel</Button>
				<Button
					variant="primary"
					size="sm"
					disabled={targets.length === 0 && !inputValue.trim()}
					onclick={handleSave}
				>
					Apply to draft
				</Button>
			</div>
		</div>
	{/snippet}
</Modal>
