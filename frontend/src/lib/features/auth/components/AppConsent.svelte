<!--
	The consent card an app or device sign-in shows before Allow, inside an
	AuthCard: the app's name, who is signed in, the facts to check, what the
	credential may do for this account's role, a warning in amber, the limit
	alert and the Deny or Cancel and Allow row. `/connect` and `/connect/device`
	share it so both ask in the same words.
-->
<script lang="ts">
	import { TriangleAlert } from 'lucide-svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';

	interface Fact {
		term: string;
		value: string;
		/** Printed in spaced mono, for a code compared character by character. */
		code?: boolean;
	}

	interface Props {
		/** The app's name from the server's settings, never from the request. */
		clientName: string;
		/** The rows to check before allowing, in order. */
		facts: Fact[];
		/** A device session (the API with the account's role), else an app password. */
		deviceSession: boolean;
		replacesExisting: boolean;
		/** The account holds the most credentials of this kind: Allow is locked. */
		atLimit: boolean;
		/** The amber line saying when to allow. */
		warning: string;
		/** The decision is in flight. */
		pending: boolean;
		cancelLabel: string;
		/** Move focus to the title when the card appears (it replaced the focused control). */
		focusTitle?: boolean;
		onallow: () => void;
		oncancel: () => void;
	}

	let {
		clientName,
		facts,
		deviceSession,
		replacesExisting,
		atLimit,
		warning,
		pending,
		cancelLabel,
		focusTitle = false,
		onallow,
		oncancel
	}: Props = $props();

	const signedInAs = $derived(
		authStore.user?.username_display ?? authStore.user?.username ?? authStore.user?.display_name
	);

	function focusOnMount(node: HTMLElement) {
		if (focusTitle) node.focus();
	}
</script>

<!-- The title is focusable only for focusTitle, and only by script (-1), as in Modal. -->
<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<h2
	class={['connect-title', focusTitle && 'focus:outline-none']}
	tabindex={focusTitle ? -1 : undefined}
	use:focusOnMount
>
	Connect {clientName}?
</h2>
<p class="connect-line">
	<strong>{clientName}</strong> wants to use DroppedNeedle as
	<strong>{signedInAs}</strong>.
</p>
<dl class="connect-facts">
	{#each facts as fact (fact.term)}
		<dt>{fact.term}</dt>
		<dd class:connect-code={fact.code}>{fact.value}</dd>
	{/each}
</dl>
<p class="connect-line connect-line--small">
	{#if deviceSession}
		This app can use the DroppedNeedle API with your account's permissions.
		{#if authStore.isAdmin}
			This includes administrator actions.
		{:else if authStore.isTrusted}
			This includes library curation.
		{/if}
		Revoke the device session any time under Profile, Sessions.
		{#if replacesExisting}
			This replaces the session for this app on this device.
		{/if}
	{:else}
		Revoke it any time under Profile, Connect Apps.
		{#if replacesExisting}It replaces your app-password of that name.{/if}
	{/if}
</p>
<p class="connect-warn" role="note">
	<TriangleAlert class="mt-0.5 size-4 shrink-0" aria-hidden="true" />
	<span>{warning}</span>
</p>
{#if atLimit}
	<p class="text-sm font-semibold text-error" role="alert">
		{#if deviceSession}
			Device session limit reached. Revoke one under Profile, Sessions first.
		{:else}
			You have the most app-passwords allowed. Revoke one under Profile, Connect Apps first.
		{/if}
	</p>
{/if}
<div class="flex w-full gap-2">
	<Button variant="paper" size="display" class="flex-1" onclick={oncancel} disabled={pending}>
		{cancelLabel}
	</Button>
	<Button
		variant="primary"
		size="display"
		class="flex-1"
		onclick={onallow}
		loading={pending}
		disabled={pending || atLimit}
	>
		Allow
	</Button>
</div>

<style>
	.connect-title {
		font-family: var(--font-display);
		font-size: 1.75rem;
		font-weight: 400;
		line-height: 1;
		letter-spacing: 0.02em;
		text-transform: uppercase;
		overflow-wrap: anywhere;
	}
	.connect-line {
		font-size: 0.9375rem;
		line-height: 1.5;
		color: var(--dn-muted);
	}
	.connect-line strong {
		color: var(--dn-paper-content);
	}
	.connect-line--small {
		font-size: 0.8125rem;
	}
	.connect-facts {
		display: grid;
		grid-template-columns: auto 1fr;
		gap: 0.375rem 1rem;
		width: 100%;
		padding: 0.875rem 1rem;
		border: 1.5px solid var(--dn-edge);
		border-radius: 0.5rem;
		text-align: left;
		font-size: 0.875rem;
	}
	.connect-facts dt {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		letter-spacing: 0.14em;
		line-height: 1.6rem;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.connect-facts dd {
		overflow-wrap: anywhere;
		font-weight: 600;
		line-height: 1.6rem;
	}
	.connect-facts .connect-code {
		font-family: var(--font-mono);
		letter-spacing: 0.14em;
	}
	.connect-warn {
		display: flex;
		align-items: flex-start;
		gap: 0.5rem;
		text-align: left;
		font-size: 0.875rem;
		font-weight: 600;
		color: var(--color-warning);
	}
</style>
