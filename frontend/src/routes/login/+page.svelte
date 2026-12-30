<script lang="ts">
	import '../../auth.css';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { ApiError } from '$lib/api/errors';
	import { getAuthProvidersQuery } from '$lib/features/auth/queries/AuthProvidersQuery.svelte';
	import {
		createJellyfinLoginMutation,
		createLocalLoginMutation,
		createOidcAuthorizeMutation
	} from '$lib/features/auth/queries/AuthMutations.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { providerUnavailableMessage } from '$lib/utils/serviceError';
	import { takeSignInReturn } from '$lib/utils/signInReturn';
	import { markSsoAutoStart, ssoAutoStartedRecently } from '$lib/utils/ssoAutoStart';
	import { outsideLink } from '$lib/ui/outsideLink';
	import { createPlexStartMutation } from '$lib/features/settings/queries/plex.svelte';
	import { pollPlexFlow } from '$lib/features/settings/queries/plex.svelte';
	import {
		toAuthUser,
		type AuthProviders,
		type SessionUserLike
	} from '$lib/features/auth/queries/types';
	import { onDestroy } from 'svelte';
	import JellyfinIcon from '$lib/media/icons/JellyfinIcon.svelte';
	import PlexIcon from '$lib/media/icons/PlexIcon.svelte';
	import { Link2, UserRound } from 'lucide-svelte';
	import AuthCard from '$lib/ui/AuthCard.svelte';
	import AuthFrame from '$lib/ui/AuthFrame.svelte';
	import Button from '$lib/ui/Button.svelte';
	import PasswordField from '$lib/ui/PasswordField.svelte';
	import TextField from '$lib/ui/TextField.svelte';

	type Tab = 'local' | 'plex' | 'jellyfin' | 'oidc';

	const DEFAULT_PROVIDERS: AuthProviders = {
		local: true,
		plex: false,
		jellyfin: false,
		oidc: false,
		oidc_auto_redirect: false,
		min_password_length: 8
	};

	const providersQuery = getAuthProvidersQuery();
	const providers = $derived(providersQuery.data ?? DEFAULT_PROVIDERS);

	// The server sends a single sign-on return that did not sign in back here
	// with `?reason=<code>`; Continue with SSO is the retry.
	const SSO_RETURN_MESSAGES = new Map([
		['cancelled', 'Single sign-on was cancelled.'],
		['failed', 'Single sign-on failed. Try again.'],
		['unavailable', 'Single sign-on is unavailable. Try again later.'],
		['setup_required', 'Finish first-admin setup with the code from the server log.']
	]);
	const ssoReturnMessage = SSO_RETURN_MESSAGES.get(page.url.searchParams.get('reason') ?? '');

	let activeTab = $state<Tab>(ssoReturnMessage ? 'oidc' : 'local');
	// auto-select a tab once providers load, but never override a user's choice
	let tabInitialised = false;
	$effect(() => {
		if (tabInitialised || !providersQuery.isSuccess) return;
		tabInitialised = true;
		if (ssoReturnMessage) {
			if (providers.oidc) return;
			activeTab = 'local';
		}
		if (!providers.local && providers.plex) activeTab = 'plex';
		else if (!providers.local && providers.jellyfin) activeTab = 'jellyfin';
		else if (!providers.local && providers.oidc) activeTab = 'oidc';
	});

	let username = $state('');
	let password = $state('');
	let showPassword = $state(false);
	let localError = $state<string | null>(null);
	const localLogin = createLocalLoginMutation();

	let jfUsername = $state('');
	let jfPassword = $state('');
	let jfShowPassword = $state(false);
	let jfError = $state<string | null>(null);
	const jellyfinLogin = createJellyfinLoginMutation();

	// plex PIN request is a mutation; authorisation is polled imperatively
	const PLEX_MAX_POLL_ATTEMPTS = 60;
	let plexLoading = $state(false);
	let plexAuthorizeUrl = $state<string | null>(null);
	let plexError = $state<string | null>(null);
	let plexPollInterval: ReturnType<typeof setInterval> | null = null;
	let plexSession = 0;
	const plexPin = createPlexStartMutation();

	let oidcLoading = $state(false);
	let oidcError = $state<string | null>(ssoReturnMessage ?? null);
	const oidcAuthorize = createOidcAuthorizeMutation();

	function stopPlexPolling() {
		plexSession += 1;
		if (plexPollInterval) {
			clearInterval(plexPollInterval);
			plexPollInterval = null;
		}
		plexLoading = false;
		plexAuthorizeUrl = null;
	}

	onDestroy(() => {
		stopPlexPolling();
	});

	function storeSession(data: { user: SessionUserLike }) {
		authStore.setUser(toAuthUser(data.user));
		goto(withBasePath(takeSignInReturn()));
	}

	async function handleLocalLogin() {
		if (localLogin.isPending) return;
		localError = null;
		try {
			storeSession(await localLogin.mutateAsync({ username, password }));
		} catch (e) {
			localError = e instanceof ApiError ? e.message : 'Could not reach the server';
		}
	}

	async function handleJellyfinLogin() {
		if (jellyfinLogin.isPending) return;
		jfError = null;
		try {
			storeSession(await jellyfinLogin.mutateAsync({ username: jfUsername, password: jfPassword }));
		} catch (e) {
			jfError = e instanceof ApiError ? e.message : 'Could not reach the server';
		}
	}

	/** What to say when the server or a provider asked this sign-in to wait. */
	function waitMessage(error: unknown): string | null {
		if (error instanceof ApiError && error.status === 429) {
			return 'Too many attempts. Wait a moment and try again.';
		}
		return providerUnavailableMessage(error);
	}

	async function handlePlexLogin() {
		if (plexLoading) return;
		const session = ++plexSession;
		plexError = null;
		plexLoading = true;
		plexAuthorizeUrl = null;
		if (plexPollInterval) {
			clearInterval(plexPollInterval);
			plexPollInterval = null;
		}
		try {
			const { pin_id, authorize_url } = await plexPin.mutateAsync({ purpose: 'login' });
			if (session !== plexSession) return;
			const authorizeLink = outsideLink(authorize_url);
			if (!authorizeLink) {
				plexError = 'Sign-in provider address refused';
				plexLoading = false;
				return;
			}
			plexAuthorizeUrl = authorizeLink;
			window.open(authorizeLink, '_blank', 'width=800,height=600,noopener,noreferrer');

			let attempts = 0;
			const timer = setInterval(async () => {
				if (session !== plexSession) {
					clearInterval(timer);
					return;
				}
				attempts += 1;
				if (attempts > PLEX_MAX_POLL_ATTEMPTS) {
					clearInterval(timer);
					if (session !== plexSession) return;
					stopPlexPolling();
					plexError = 'Plex sign-in timed out. Try again.';
					return;
				}
				try {
					const data = await pollPlexFlow('login', pin_id);
					if (session !== plexSession) {
						clearInterval(timer);
						return;
					}
					if (data.completed === false) return;
					stopPlexPolling();
					if (data.user) {
						storeSession({ user: data.user });
					}
				} catch (e) {
					clearInterval(timer);
					if (session !== plexSession) return;
					stopPlexPolling();
					plexError =
						providerUnavailableMessage(e) ??
						(e instanceof ApiError
							? e.status === 403 && e.message
								? e.message
								: 'Plex access denied'
							: 'Plex login failed');
				}
			}, 2000);
			plexPollInterval = timer;
		} catch (e) {
			if (session !== plexSession) return;
			plexError =
				waitMessage(e) ??
				(e instanceof ApiError && e.status === 403 && e.message
					? e.message
					: 'Plex login unavailable');
			plexLoading = false;
			plexAuthorizeUrl = null;
		}
	}

	// `replace` keeps the login page out of the tab's history, so Back from
	// the provider does not land on it and start single sign-on again.
	async function handleOidcLogin({ replace = false } = {}) {
		if (oidcLoading) return;
		oidcError = null;
		oidcLoading = true;
		try {
			const { authorize_url } = await oidcAuthorize.mutateAsync();
			// The address starts with whatever the identity provider's discovery
			// document names, and assigning a script address here would run it.
			const authorizeLink = outsideLink(authorize_url);
			if (!authorizeLink) {
				oidcError = 'Sign-in provider address refused';
				oidcLoading = false;
				return;
			}
			if (replace) window.location.replace(authorizeLink);
			else window.location.href = authorizeLink;
		} catch (e) {
			oidcError =
				waitMessage(e) ??
				(e instanceof ApiError && e.status === 403 && e.message
					? e.message
					: 'SSO is not configured');
			oidcLoading = false;
		}
	}

	// With "go straight to single sign-on" on, the page starts it once on
	// load; `?local` shows the sign-in methods instead, for an admin who
	// can't use single sign-on. Once per load, so a refused start shows
	// its error rather than trying again, and not when this tab started it
	// under a minute ago, so a sign-in that comes straight back stops here.
	// A late providers answer never cuts off a sign-in the person started.
	let tabChosen = $state(false);
	const interacted = $derived(
		tabChosen ||
			username !== '' ||
			password !== '' ||
			localLogin.isPending ||
			jellyfinLogin.isPending ||
			plexLoading
	);
	let autoStartDecided = false;
	$effect(() => {
		if (autoStartDecided || !providersQuery.isSuccess) return;
		autoStartDecided = true;
		if (!providers.oidc_auto_redirect || page.url.searchParams.has('local')) return;
		if (interacted || ssoAutoStartedRecently()) return;
		markSsoAutoStart();
		activeTab = 'oidc';
		void handleOidcLogin({ replace: true });
	});

	const availableTabs = $derived(
		(['local', 'plex', 'jellyfin', 'oidc'] as Tab[]).filter((t) => providers[t])
	);

	const TAB_LABELS: Record<Tab, string> = {
		local: 'Username',
		plex: 'Plex',
		jellyfin: 'Jellyfin',
		oidc: 'SSO'
	};

	const activeError = $derived(
		{ local: localError, plex: plexError, jellyfin: jfError, oidc: oidcError }[activeTab]
	);
</script>

<svelte:head>
	<title>Sign in - DroppedNeedle</title>
</svelte:head>

<AuthFrame kicker="Sign in to continue">
	<AuthCard error={activeError} tabs={availableTabs.length > 1 ? methodTabs : undefined}>
		{#if activeTab === 'local' && providers.local}
			<form
				onsubmit={(e) => {
					e.preventDefault();
					void handleLocalLogin();
				}}
				class="flex flex-col gap-5"
			>
				<TextField
					label="Username"
					placeholder="Username"
					bind:value={username}
					required
					autocomplete="username"
				/>
				<div>
					<PasswordField
						label="Password"
						placeholder="Password"
						required
						bind:value={password}
						bind:shown={showPassword}
					/>
					<div class="mt-2 flex justify-end">
						<a href={withBasePath('/recover-password')} class="text-sm">Forgot password?</a>
					</div>
				</div>
				<Button
					type="submit"
					variant="primary"
					size="display"
					class="w-full"
					loading={localLogin.isPending}
				>
					Sign in
				</Button>
			</form>
		{:else if activeTab === 'jellyfin'}
			<form
				onsubmit={(e) => {
					e.preventDefault();
					void handleJellyfinLogin();
				}}
				class="flex flex-col gap-5"
			>
				<h2 class="login-method">Sign in with your Jellyfin account</h2>
				<TextField
					label="Username"
					placeholder="Jellyfin username"
					bind:value={jfUsername}
					required
					autocomplete="username"
				/>
				<!-- Not required: Jellyfin allows users without a password, and the server decides. -->
				<PasswordField
					label="Password"
					placeholder="Password"
					bind:value={jfPassword}
					bind:shown={jfShowPassword}
				/>
				<Button
					type="submit"
					variant="primary"
					size="display"
					class="w-full"
					loading={jellyfinLogin.isPending}
				>
					Sign in with Jellyfin
				</Button>
			</form>
		{:else if activeTab === 'plex'}
			<div class="flex flex-col gap-5">
				<div>
					<h2 class="login-method">Sign in with your Plex account</h2>
					<p class="login-line">
						A Plex login window will open. Sign in there and return to this page.
					</p>
				</div>
				<Button
					variant="primary"
					size="display"
					class="w-full"
					loading={plexLoading}
					loadingLabel="Waiting for Plex…"
					onclick={() => void handlePlexLogin()}
				>
					<PlexIcon class="size-5 text-current" />
					Continue with Plex
				</Button>
				{#if plexLoading}
					<div class="flex flex-wrap items-center justify-between gap-2">
						{#if plexAuthorizeUrl}
							<a
								href={outsideLink(plexAuthorizeUrl)}
								target="_blank"
								rel="noopener noreferrer"
								class="text-sm underline underline-offset-2"
							>
								Open sign-in page
							</a>
						{/if}
						<Button variant="ghost" size="sm" onclick={stopPlexPolling}>Cancel</Button>
					</div>
				{/if}
			</div>
		{:else if activeTab === 'oidc'}
			<div class="flex flex-col gap-5">
				<p class="login-line wrap-anywhere">
					{providers.oidc_login_description ||
						"Sign in using your organisation's single sign-on provider."}
				</p>
				<Button
					variant="primary"
					size="display"
					wrap
					class="login-sso-btn w-full"
					loading={oidcLoading}
					onclick={() => void handleOidcLogin()}
				>
					<span class="wrap-anywhere">{providers.oidc_button_label || 'Continue with SSO'}</span>
				</Button>
			</div>
		{:else if availableTabs.length === 0}
			<p class="login-line">No sign-in method is set up. Ask the server's admin.</p>
		{/if}
	</AuthCard>
</AuthFrame>

{#snippet methodTabs()}
	{#each availableTabs as tab (tab)}
		<button
			type="button"
			class="dn-auth-tab"
			aria-pressed={activeTab === tab}
			onclick={() => {
				tabChosen = true;
				activeTab = tab;
			}}
		>
			{#if tab === 'plex'}<PlexIcon class="text-current" />
			{:else if tab === 'jellyfin'}<JellyfinIcon class="text-current" />
			{:else if tab === 'oidc'}<Link2 aria-hidden="true" />
			{:else}<UserRound aria-hidden="true" />
			{/if}
			<span class="dn-auth-tab__label">{TAB_LABELS[tab]}</span>
		</button>
	{/each}
{/snippet}

<style>
	.login-method {
		font-family: var(--font-display);
		font-size: 1.625rem;
		font-weight: 400;
		line-height: 1;
		letter-spacing: 0.02em;
		text-transform: uppercase;
		color: var(--dn-paper-content);
	}
	.login-line {
		margin-top: 0.625rem;
		font-size: 0.9375rem;
		line-height: 1.45;
		color: var(--dn-muted);
	}
	.login-line:first-child {
		margin-top: 0;
	}
	:global(.login-sso-btn) {
		justify-content: center;
		text-align: center;
	}
</style>
