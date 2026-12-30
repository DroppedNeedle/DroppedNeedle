<!--
	Asks before doing something, on top of Modal. Confirming runs `onconfirm`:
	the dialog stays open and busy until that settles, closes when it succeeds
	and shows the error when it fails. `phrase` makes the user type a word
	first. `icon` sets a mark beside the title, tinted by `tone`, and
	`focusTitle` puts focus on the title rather than the first control.
	`oncancel` runs when the dialog is cancelled or dismissed without
	confirming; `onclose` runs once on every close, confirmed or not.
	`paper` passes Modal's paper stock through.
	Replaces `window.confirm`, the one-off confirm modals such as
	DeleteAlbumModal, and the typed-phrase confirmations in library management.
-->
<script lang="ts">
	import type { Snippet } from 'svelte';
	import AsyncButton from './AsyncButton.svelte';
	import Button, { type KitIcon } from './Button.svelte';
	import Input from './Input.svelte';
	import Modal from './Modal.svelte';

	interface Props {
		open: boolean;
		title: string;
		/** Plain text. Use `children` when the message needs markup or extra controls. */
		message?: string;
		confirmLabel?: string;
		cancelLabel?: string;
		tone?: 'primary' | 'warning' | 'danger';
		icon?: KitIcon;
		focusTitle?: boolean;
		/** The user must type this exactly before Confirm unlocks. */
		phrase?: string;
		/** A mutation's `isPending`, when the caller runs the work itself. */
		pending?: boolean;
		/** False when there turns out to be nothing to confirm: only the cancel button shows. */
		canConfirm?: boolean;
		/** Paper stock and an Anton title (Modal's `paper`). */
		paper?: boolean;
		onconfirm: () => unknown;
		oncancel?: () => void;
		onclose?: () => void;
		children?: Snippet;
	}

	let {
		open = $bindable(false),
		title,
		message,
		confirmLabel = 'Confirm',
		cancelLabel = 'Cancel',
		tone = 'primary',
		icon,
		focusTitle = false,
		phrase,
		pending = false,
		canConfirm = true,
		paper = false,
		onconfirm,
		oncancel,
		onclose,
		children
	}: Props = $props();

	const phraseId = $props.id();

	let running = $state(false);
	let confirmed = false;
	let closed = false;
	let error = $state<string | null>(null);
	let typed = $state('');
	const busy = $derived(pending || running);
	const iconTone = $derived(
		tone === 'danger' ? 'error' : tone === 'warning' ? 'warning' : 'accent'
	);

	$effect(() => {
		if (open) {
			confirmed = false;
			closed = false;
			error = null;
			typed = '';
		}
	});

	function finishClose() {
		if (closed) return;
		closed = true;
		if (!confirmed) oncancel?.();
		onclose?.();
	}

	async function confirm() {
		running = true;
		error = null;
		try {
			await onconfirm();
			confirmed = true;
		} catch (e) {
			error = e instanceof Error && e.message ? e.message : 'That did not work. Try again.';
		} finally {
			running = false;
		}
		if (confirmed) {
			open = false;
			finishClose();
		}
	}

	function cancel() {
		open = false;
		finishClose();
	}
</script>

<Modal
	bind:open
	{title}
	{icon}
	{iconTone}
	{focusTitle}
	{paper}
	dismissible={!busy}
	onclose={finishClose}
>
	{#if message}
		<p class="text-muted">{message}</p>
	{/if}
	{@render children?.()}

	{#if phrase}
		<label class="mt-4 block text-sm" for={phraseId}>
			Type <strong>{phrase}</strong> to continue
		</label>
		<Input
			id={phraseId}
			label="Type {phrase} to continue"
			{paper}
			class="mt-1 w-full"
			autocomplete="off"
			spellcheck="false"
			bind:value={typed}
			disabled={busy}
		/>
	{/if}

	{#if error}
		<div class="alert alert-error mt-3 text-sm" role="alert">
			<span>{error}</span>
		</div>
	{/if}

	{#snippet actions()}
		<Button variant="ghost" onclick={cancel} disabled={busy}>
			{cancelLabel}
		</Button>
		{#if canConfirm}
			<AsyncButton
				variant={tone}
				onclick={confirm}
				pending={busy}
				disabled={Boolean(phrase) && typed !== phrase}
			>
				{confirmLabel}
			</AsyncButton>
		{/if}
	{/snippet}
</Modal>
