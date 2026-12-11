<script lang="ts">
	import '../../../auth.css';
	import { page } from '$app/state';
	import { onMount } from 'svelte';
	import { Check, KeyRound, X } from 'lucide-svelte';
	import { ApiError } from '$lib/api/errors';
	import type { components } from '$lib/api/v3/openapi';
	import AppConsent from '$lib/features/auth/components/AppConsent.svelte';
	import { framed } from '$lib/features/auth/state/appHandBack';
	import {
		createDeviceDecisionMutation,
		createDeviceLookupMutation
	} from '$lib/features/profile/queries/connect-apps.svelte';
	import AuthCard from '$lib/ui/AuthCard.svelte';
	import AuthFrame from '$lib/ui/AuthFrame.svelte';
	import Button from '$lib/ui/Button.svelte';
	import TextField from '$lib/ui/TextField.svelte';

	const lookup = createDeviceLookupMutation();
	const decision = createDeviceDecisionMutation();
	const inFrame = framed();
	let code = $state('');
	let view = $state<components['schemas']['DeviceConsentView'] | null>(null);
	let outcome = $state<'approved' | 'denied' | null>(null);
	let problem = $state<string | null>(null);

	function showError(cause: unknown) {
		if (cause instanceof ApiError && cause.status === 404) {
			problem = 'Code not found or expired. Check your device.';
		} else if (cause instanceof ApiError && cause.status === 429) {
			problem = 'Too many attempts. Wait a moment and try again.';
		} else {
			problem = cause instanceof ApiError ? cause.message : 'Could not reach the server.';
		}
	}

	async function review() {
		if (inFrame || !code.trim() || lookup.isPending) return;
		problem = null;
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
		problem = null;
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
			const status = cause instanceof ApiError ? cause.status : 0;
			const details =
				cause instanceof ApiError ? (cause.details as { at_limit?: unknown } | null) : null;
			if (status === 409 && details?.at_limit === true && view) {
				// The allowance filled meanwhile: lock Allow, keep Deny.
				view.at_limit = true;
			} else if (status === 404 || status === 409) {
				// An expired, replaced or changed grant cannot be decided again: ask for the code.
				view = null;
			}
		} finally {
			decision.reset();
		}
	}

	onMount(() => {
		const prefilled = new URLSearchParams(page.url.hash.slice(1)).get('code');
		// Read once: a reload after deciding must not look the code up again.
		// The browser's own history, as SvelteKit's may not be started yet.
		if (page.url.hash) {
			history.replaceState(history.state, '', page.url.pathname + page.url.search);
		}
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
	{#if inFrame}
		<AuthCard
			icon={KeyRound}
			centred
			error="Open this page in its own browser tab to link a device."
		/>
	{:else if outcome === 'approved'}
		<AuthCard icon={Check} title="Device approved" lead="Go back to your device." centred />
	{:else if outcome === 'denied'}
		<AuthCard icon={X} title="Request denied" centred />
	{:else if view}
		<AuthCard icon={KeyRound} centred error={problem}>
			<AppConsent
				clientName={view.client_name}
				facts={[
					{ term: 'Code', value: view.user_code, code: true },
					...(view.device_name ? [{ term: 'Device', value: view.device_name }] : [])
				]}
				deviceSession
				replacesExisting={view.replaces_existing}
				atLimit={view.at_limit}
				warning="Only allow a device you started signing in and have in front of you."
				pending={decision.isPending}
				cancelLabel="Deny"
				focusTitle
				onallow={() => respond(true)}
				oncancel={() => respond(false)}
			/>
		</AuthCard>
	{:else}
		<AuthCard icon={KeyRound} title="Enter the code" lead="Shown on your device." error={problem}>
			<form
				class="flex flex-col gap-5"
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
					size="display"
					class="w-full"
					loading={lookup.isPending}
					disabled={!code.trim() || lookup.isPending}
				>
					Review device
				</Button>
			</form>
		</AuthCard>
	{/if}
</AuthFrame>
