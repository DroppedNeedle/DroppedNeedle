<!--
	Shows the current toast from `toastStore`. Mount it once in the app shell.
	A solid surface with an edge and icon in the toast's tone; the words carry
	the meaning, never the colour alone. A toast may lead with bold words and
	carry up to four buttons: its action, then a question and its choices,
	which wrap to a second row when they do not fit. An error's ref is shown in a
	box to select, with Copy where the page has a clipboard.
-->
<script lang="ts">
	import { Check, Info, TriangleAlert, X } from 'lucide-svelte';
	import { toastStore, type ToastAction } from '$lib/stores/toast';
	import Button from './Button.svelte';
	import IconButton from './IconButton.svelte';

	interface Props {
		/** Lifts the toast clear of the player bar. */
		abovePlayer?: boolean;
	}

	let { abovePlayer = false }: Props = $props();

	// Whole class strings, so Tailwind's scan finds every one.
	const tones: Record<string, { edge: string; icon: string }> = {
		success: { edge: 'border-success/50', icon: 'text-success' },
		error: { edge: 'border-error/55', icon: 'text-error' },
		warning: { edge: 'border-warning/55', icon: 'text-warning' },
		info: { edge: 'border-info/50', icon: 'text-info' }
	};

	function runAction(action: ToastAction) {
		// Taken before hiding: hiding empties the toast the action reads from.
		const { run } = action;
		toastStore.hide();
		void run();
	}

	// Plain-http pages have no clipboard; the ref stays selectable there.
	const canCopy = typeof navigator !== 'undefined' && !!navigator.clipboard?.writeText;

	function copyRef(ref: string) {
		// A refused write leaves the ref selectable in the toast.
		void navigator.clipboard.writeText(ref).catch(() => undefined);
	}
</script>

{#if $toastStore}
	{@const tone: string = $toastStore.type}
	{@const look = tones[tone] ?? tones.info}
	{@const choices = $toastStore.choices}
	{@const ref = $toastStore.ref}
	{@const hasStubOnly = Boolean($toastStore.action && !choices && !ref)}
	<div
		class="droppedneedle-toast fixed left-1/2 z-80 -translate-x-1/2"
		class:droppedneedle-toast--player={abovePlayer}
	>
		<div
			role={tone === 'error' ? 'alert' : 'status'}
			class="flex min-w-64 max-w-md items-center gap-3 rounded-box border bg-base-200 py-2 pr-2 pl-3 text-base-content shadow-lg motion-safe:animate-fade-in-up {look.edge}"
		>
			{#if tone === 'success'}
				<Check class="size-5 shrink-0 {look.icon}" aria-hidden="true" />
			{:else if tone === 'error'}
				<X class="size-5 shrink-0 {look.icon}" aria-hidden="true" />
			{:else if tone === 'warning'}
				<TriangleAlert class="size-5 shrink-0 {look.icon}" aria-hidden="true" />
			{:else}
				<Info class="size-5 shrink-0 {look.icon}" aria-hidden="true" />
			{/if}
			<div
				class="flex min-w-0 grow items-center gap-x-3 gap-y-2 {hasStubOnly
					? 'flex-nowrap'
					: 'flex-wrap'}"
			>
				<span class="min-w-0 text-sm break-words {hasStubOnly ? 'grow' : ''}">
					{#if $toastStore.title}<strong>{$toastStore.title}</strong>{/if}
					{$toastStore.message}
				</span>
				{#if ref}
					<div class="flex w-full flex-wrap items-center gap-2">
						<span class="text-sm text-muted">Ref</span>
						<span
							class="rounded border border-line px-2 py-0.5 font-mono text-sm font-semibold break-all select-all"
						>
							{ref}
						</span>
						{#if canCopy}
							<Button variant="outline" size="xs" onclick={() => copyRef(ref)}>Copy</Button>
						{/if}
					</div>
					<p class="w-full text-xs text-muted">Give this ref to your admin.</p>
				{/if}
				{#if $toastStore.action || choices}
					<div
						class="flex items-center gap-2 {hasStubOnly
							? 'shrink-0 border-l border-dashed border-line pl-2.5'
							: 'flex-wrap'}"
					>
						{#if $toastStore.action}
							{@const action = $toastStore.action}
							<Button variant="outline" size="xs" onclick={() => runAction(action)}>
								{action.label}
							</Button>
						{/if}
						{#if choices}
							<span class="font-mono text-xs tracking-wide text-muted uppercase">
								{choices.ask}
							</span>
							{#each choices.actions.slice(0, 3) as choice (choice.label)}
								<Button variant="outline" size="xs" onclick={() => runAction(choice)}>
									{choice.label}
								</Button>
							{/each}
						{/if}
					</div>
				{/if}
			</div>
			<IconButton size="xs" icon={X} label="Dismiss" onclick={() => toastStore.hide()} />
		</div>
	</div>
{/if}

<style>
	/* On touch or coarse pointers its small buttons take a finger's room, and keep their look. */
	@media (hover: none), (pointer: coarse) {
		.droppedneedle-toast :global(.btn) {
			position: relative;
		}
		.droppedneedle-toast :global(.btn::after) {
			position: absolute;
			inset: -0.625rem;
			content: '';
		}
	}
</style>
