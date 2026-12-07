<script lang="ts">
	import '../../../auth.css';
	import { page } from '$app/state';
	import { onMount } from 'svelte';
	import { KeyRound, TriangleAlert } from 'lucide-svelte';
	import { ApiError } from '$lib/api/errors';
	import type { components } from '$lib/api/v3/openapi';
	import { framed } from '$lib/features/auth/state/appHandBack';
	import {
		createDeviceDecisionMutation,
		createDeviceLookupMutation
	} from '$lib/features/profile/queries/connect-apps.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import AuthCard from '$lib/ui/AuthCard.svelte';
	import AuthFrame from '$lib/ui/AuthFrame.svelte';
	import Button from '$lib/ui/Button.svelte';
	import TextField from '$lib/ui/TextField.svelte';

	const lookup = createDeviceLookupMutation();
	const decision = createDeviceDecisionMutation();
	const inFrame = framed();
	const signedInAs = $derived(
		authStore.user?.username_display ?? authStore.user?.username ?? authStore.user?.display_name
	);
	let code = $state('');
	let view = $state<components['schemas']['DeviceConsentView'] | null>(null);
	let outcome = $state<'approved' | 'denied' | null>(null);
	let problem = $state('');

	function showError(cause: unknown) {
		if (cause instanceof ApiError && cause.status === 404) {
			problem = 'This code is unavailable. Check the code on your device or start again there.';
		} else if (cause instanceof ApiError && cause.status === 429) {
			problem = 'Too many attempts. Wait a moment and try again.';
		} else {
			problem = cause instanceof ApiError ? cause.message : 'Could not reach the server.';
		}
	}

	async function review() {
		if (inFrame || !code.trim() || lookup.isPending) return;
		problem = '';
		try {
			view = await lookup.mutateAsync(code.trim());
		} catch (cause) {
			showError(cause);
		} finally {
			lookup.reset();
		}
	}

	async function respond(approved: boolean) {
		if (inFrame || !view || decision.isPending) return;
		problem = '';
		try {
			await decision.mutateAsync({
				user_code: view.user_code,
				request_id: view.request_id,
				approved
			});
			outcome = approved ? 'approved' : 'denied';
			view = null;
			code = '';
		} catch (cause) {
			showError(cause);
		} finally {
			decision.reset();
		}
	}

	onMount(() => {
		const prefilled = new URLSearchParams(page.url.hash.slice(1)).get('code');
		if (!inFrame && prefilled && /^[\da-z]{3}-[\da-z]{3}$/i.test(prefilled)) {
			code = prefilled;
			void review();
		}
	});
</script>

<svelte:head>
	<title>Link a device - DroppedNeedle</title>
</svelte:head>

<AuthFrame kicker="Link a device">
	<AuthCard icon={KeyRound} centred>
		{#if inFrame}
			<p role="alert">Open this page in its own browser tab to link a device.</p>
		{:else if outcome}
			<h2 class="text-2xl font-semibold">
				{outcome === 'approved' ? 'Device approved' : 'Request denied'}
			</h2>
			<p role="status">
				{outcome === 'approved'
					? 'You can return to your device to finish signing in.'
					: 'The device was denied access.'}
			</p>
		{:else if view}
			<h2 class="text-2xl font-semibold">Connect {view.client_name}?</h2>
			<p>This app wants to use DroppedNeedle as <strong>{signedInAs}</strong>.</p>
			<dl class="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-sm">
				<dt>Code</dt>
				<dd class="font-mono font-semibold tracking-widest">{view.user_code}</dd>
				{#if view.device_name}
					<dt>Device</dt>
					<dd class="break-words">{view.device_name}</dd>
				{/if}
			</dl>
			<p class="text-sm">
				This device can use the DroppedNeedle API with your account’s permissions.
				{#if authStore.isAdmin}This includes administrator actions.{/if}
				Revoke it any time under Profile, Sessions.
				{#if view.replaces_existing}This replaces the existing session for this device.{/if}
			</p>
			<p class="flex gap-2 text-sm" role="note">
				<TriangleAlert class="mt-0.5 size-4 shrink-0" aria-hidden="true" />
				<span>Only allow it if you started sign-in and the code matches your device.</span>
			</p>
			{#if view.at_limit}
				<p role="alert" class="text-sm text-error">
					Device session limit reached. Revoke one under Profile, Sessions first.
				</p>
			{/if}
			<div class="flex w-full gap-2">
				<Button
					variant="paper"
					class="flex-1"
					onclick={() => respond(false)}
					disabled={decision.isPending}
				>
					Deny
				</Button>
				<Button
					variant="primary"
					class="flex-1"
					onclick={() => respond(true)}
					disabled={decision.isPending || view.at_limit}
				>
					Allow
				</Button>
			</div>
		{:else}
			<h2 class="text-2xl font-semibold">Enter the code shown on your device</h2>
			<form
				class="flex w-full flex-col gap-3"
				onsubmit={(event) => {
					event.preventDefault();
					void review();
				}}
			>
				<TextField
					label="Device code"
					bind:value={code}
					placeholder="ABC-234"
					maxlength={16}
					autocomplete="one-time-code"
					mono
					required
				/>
				<Button
					type="submit"
					variant="primary"
					loading={lookup.isPending}
					disabled={!code.trim() || lookup.isPending}
				>
					Review device
				</Button>
			</form>
		{/if}
		{#if problem}<p role="alert" class="text-sm text-error">{problem}</p>{/if}
	</AuthCard>
</AuthFrame>
