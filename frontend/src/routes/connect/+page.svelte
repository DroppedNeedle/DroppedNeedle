<script lang="ts">
	// App connect: a native app opened this tab to request access for
	// the signed-in user. The page shows what is asked (the app's name comes
	// from the server, never from the address) and hands the result back to
	// the app only after the user allows it here.
	import '../../auth.css';
	import { page } from '$app/state';
	import { ApiError } from '$lib/api/errors';
	import {
		createAuthorizeAppConnectMutation,
		getAppConnectRequestQuery,
		type AppConnectQuery
	} from '$lib/features/profile/queries/connect-apps.svelte';
	import type {
		AppConnectAccess,
		ConnectRequest
	} from '$lib/features/profile/queries/connect-apps.svelte';
	import AppConsent from '$lib/features/auth/components/AppConsent.svelte';
	import { appAddress, framed, handBack } from '$lib/features/auth/state/appHandBack';
	import { KeyRound } from 'lucide-svelte';
	import AuthCard from '$lib/ui/AuthCard.svelte';
	import AuthFrame from '$lib/ui/AuthFrame.svelte';
	import Button from '$lib/ui/Button.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';

	// What the app asked for, as it put it in the address; the server checks
	// every field.
	function readRequest(): ConnectRequest {
		const params = page.url.searchParams;
		const field = (key: string) => params.get(key) ?? '';
		return {
			response_type: field('response_type'),
			client_id: field('client_id'),
			redirect_uri: field('redirect_uri'),
			code_challenge: field('code_challenge'),
			code_challenge_method: field('code_challenge_method'),
			state: field('state'),
			name: params.get('name')
		};
	}

	function asQuery({ name, ...rest }: ConnectRequest): AppConnectQuery {
		return name === null || name === undefined ? rest : { ...rest, name };
	}

	const request = readRequest();

	// Inside another page nothing is asked: a frame could click Allow.
	const inFrame = framed();
	const requestQuery = getAppConnectRequestQuery(() => (inFrame ? null : asQuery(request)));
	const authorize = createAuthorizeAppConnectMutation();
	let refused = $state<unknown>(undefined);
	let handedBack = $state<string | null>(null);

	interface Problem {
		error: string;
		backToApp: string | null;
	}

	function describe(cause: unknown): Problem {
		if (cause instanceof ApiError && cause.status === 404) {
			return { error: 'Signing in apps is not turned on for this server.', backToApp: null };
		}
		if (cause instanceof ApiError && cause.status < 500) {
			const details = cause.details as { redirect?: unknown } | null;
			return { error: cause.message, backToApp: appAddress(details?.redirect) };
		}
		return {
			error:
				cause instanceof ApiError
					? 'The server could not answer. Try again from the app.'
					: 'Could not reach the server.',
			backToApp: null
		};
	}

	const refusal = $derived(refused === undefined ? null : describe(refused));

	// Both buttons leave for the app within the click, which is what lets
	// the browser hand an app address over.
	async function allow(credentialKind: AppConnectAccess) {
		try {
			const answer = await authorize.mutateAsync({
				...request,
				confirmed_credential_kind: credentialKind
			});
			const target = appAddress(answer.redirect);
			if (!target) throw new Error('not an app address');
			handedBack = target;
			handBack(target);
		} catch (cause) {
			refused = cause;
		}
	}

	function cancel(address: string) {
		const target = appAddress(address);
		if (!target) return;
		handedBack = target;
		handBack(target);
	}
</script>

<svelte:head>
	<title>Connect an app - DroppedNeedle</title>
</svelte:head>

{#snippet problem(found: Problem)}
	<p class="connect-line" role="alert">{found.error}</p>
	{#if found.backToApp}
		<Button href={found.backToApp} variant="paper" size="sm">Back to the app</Button>
	{/if}
{/snippet}

<AuthFrame kicker="Connect an app">
	<AuthCard icon={KeyRound} centred>
		{#if handedBack}
			<p class="connect-line">Returning to the app.</p>
			<Button href={handedBack} variant="primary" size="display" class="w-full">
				Open the app
			</Button>
		{:else if inFrame}
			{@render problem({
				error: 'This page cannot be used inside another page.',
				backToApp: null
			})}
		{:else if refusal}
			{@render problem(refusal)}
		{:else}
			<QueryBoundary query={requestQuery} what="the app's request">
				{#snippet failed(cause)}
					{@render problem(describe(cause))}
				{/snippet}
				{#snippet children(view)}
					{@const deviceSession = view.credential_kind === 'device_session'}
					<AppConsent
						clientName={view.client_name}
						facts={[
							...(view.device_name ? [{ term: 'Device', value: view.device_name }] : []),
							{ term: deviceSession ? 'Device session' : 'App-password', value: view.password_name }
						]}
						{deviceSession}
						replacesExisting={view.replaces_existing}
						atLimit={view.at_limit}
						warning="Only allow this if you just tapped &quot;Sign in&quot; in this app yourself."
						pending={authorize.isPending}
						cancelLabel="Cancel"
						onallow={() => allow(view.credential_kind)}
						oncancel={() => cancel(view.cancel_redirect)}
					/>
				{/snippet}
			</QueryBoundary>
		{/if}
	</AuthCard>
</AuthFrame>

<style>
	.connect-line {
		font-size: 0.9375rem;
		line-height: 1.5;
		color: var(--dn-muted);
	}
</style>
