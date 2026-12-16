<!--
	Profile > Account as folded rows: the username, email and password, each
	with its own Save, then where the person is signed in.
-->
<script lang="ts">
	import { ApiError } from '$lib/api/errors';
	import { getAuthProvidersQuery } from '$lib/features/auth/queries/AuthProvidersQuery.svelte';
	import {
		createChangePasswordMutation,
		createSetPasswordMutation,
		createUpdateEmailMutation,
		createUpdateUsernameMutation,
		getProfileQuery
	} from '$lib/features/profile/queries/profile.svelte';
	import { getSessionsQuery } from '$lib/features/profile/queries/sessions.svelte';
	import { createProfileSection } from '$lib/features/settings/components/profileSection.svelte';
	import SettingsRow from '$lib/features/settings/components/SettingsRow.svelte';
	import SettingsValue from '$lib/features/settings/components/SettingsValue.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import PasswordField from '$lib/ui/PasswordField.svelte';
	import { guardUnsaved } from '$lib/ui/settingsSection.svelte';
	import AccountField from './AccountField.svelte';
	import SessionsManager from './SessionsManager.svelte';

	createProfileSection('account');

	const userId = authStore.user?.id ?? '';
	const profileQuery = getProfileQuery(() => userId);
	const profile = $derived(profileQuery.data);
	// Password sign-in can be turned off for the server (ALLOW_PASSWORD_LOGIN).
	const providersQuery = getAuthProvidersQuery();
	const passwordLogin = $derived(providersQuery.data?.local ?? true);
	const minPasswordLength = $derived(providersQuery.data?.min_password_length ?? 8);
	const hasLocalPassword = $derived(
		(profile?.providers ?? authStore.user?.providers ?? []).includes('local')
	);
	const sessionsQuery = getSessionsQuery();

	const usernameMutation = createUpdateUsernameMutation(userId);
	const emailMutation = createUpdateEmailMutation(userId);
	const changePassword = createChangePasswordMutation(userId);
	const setPassword = createSetPasswordMutation(userId);

	const username = $derived(profile?.username_display ?? profile?.username ?? '');

	let currentPassword = $state('');
	let newPassword = $state('');
	let passwordError = $state<string | null>(null);
	// What the row says once a save lands, chosen when it was sent.
	let passwordDone = $state<string | null>(null);
	function discardPassword() {
		currentPassword = '';
		newPassword = '';
		passwordError = null;
	}
	guardUnsaved({
		get dirty() {
			return Boolean(currentPassword || newPassword);
		},
		discard: discardPassword
	});

	async function submitPassword() {
		passwordError = null;
		passwordDone = null;
		if ([...newPassword].length < minPasswordLength) {
			passwordError = `Use at least ${minPasswordLength} characters.`;
			return;
		}
		const done = hasLocalPassword ? 'Password changed.' : 'Password set.';
		try {
			if (hasLocalPassword) {
				await changePassword.mutateAsync({
					current_password: currentPassword,
					new_password: newPassword
				});
			} else {
				await setPassword.mutateAsync({ new_password: newPassword });
			}
			currentPassword = '';
			newPassword = '';
			passwordDone = done;
		} catch (error) {
			passwordError = error instanceof ApiError ? error.message : 'Could not reach the server.';
		}
	}

	const sessions = $derived(sessionsQuery.data?.sessions);
	const apps = $derived(sessions?.filter((session) => session.kind === 'companion').length ?? 0);
	const browsers = $derived((sessions?.length ?? 0) - apps);
	function countOf(n: number, one: string, many: string): string {
		return `${n.toLocaleString()} ${n === 1 ? one : many}`;
	}
	// The kinds only when there is more than one: "2 browsers and 1 app".
	const sessionParts = $derived(
		browsers > 0 && apps > 0
			? `${countOf(browsers, 'browser', 'browsers')} and ${countOf(apps, 'app', 'apps')}`
			: undefined
	);
</script>

<div class="dn-set-rows">
	<SettingsRow block="username">
		{#snippet value()}
			<SettingsValue loading={!profile} text="@{username}" />
		{/snippet}
		<AccountField
			label="Username"
			value={username}
			autocomplete="username"
			pending={usernameMutation.isPending}
			onsave={(next) => usernameMutation.mutateAsync({ username: next })}
		/>
	</SettingsRow>
	<SettingsRow block="email">
		{#snippet value()}
			{#if profile?.email}
				<SettingsValue text={profile.email} />
			{:else}
				<SettingsValue loading={!profile} quiet="Not set" />
			{/if}
		{/snippet}
		<AccountField
			label="Email"
			type="email"
			value={profile?.email ?? ''}
			placeholder="name@example.com"
			autocomplete="email"
			pending={emailMutation.isPending}
			onsave={(next) => emailMutation.mutateAsync({ email: next || null })}
		/>
	</SettingsRow>
	<SettingsRow block="password">
		{#snippet value()}
			{#if hasLocalPassword}
				<SettingsValue text="Set" />
			{:else}
				<SettingsValue quiet="No password, you sign in another way" />
			{/if}
		{/snippet}
		{#if !passwordLogin}
			<p class="text-sm text-muted">Password sign-in is off on this server.</p>
		{:else}
			<form
				class="flex max-w-md flex-col gap-3"
				onsubmit={(event) => {
					event.preventDefault();
					void submitPassword();
				}}
			>
				{#if hasLocalPassword}
					<PasswordField
						label="Current password"
						autocomplete="current-password"
						bind:value={currentPassword}
					/>
				{:else}
					<p class="text-sm text-muted">Add one so you can also sign in with your username.</p>
				{/if}
				<PasswordField
					label="New password"
					autocomplete="new-password"
					help="At least {minPasswordLength} characters."
					error={passwordError}
					bind:value={newPassword}
				/>
				<div class="flex flex-wrap items-center gap-3">
					<AsyncButton
						type="submit"
						variant="primary"
						size="sm"
						pending={changePassword.isPending || setPassword.isPending}
						disabled={!newPassword || (hasLocalPassword && !currentPassword)}
					>
						{hasLocalPassword ? 'Change password' : 'Set password'}
					</AsyncButton>
					{#if currentPassword || newPassword}
						<Button variant="ghost" size="sm" onclick={discardPassword}>Discard</Button>
					{/if}
					<p class="text-sm text-success" role="status">{passwordDone ?? ''}</p>
				</div>
			</form>
		{/if}
	</SettingsRow>
</div>

<div class="dn-set-rows">
	<SettingsRow block="signed-in">
		{#snippet value()}
			<SettingsValue
				loading={!sessions && !sessionsQuery.isError}
				failed={!sessions && sessionsQuery.isError}
				text={countOf(sessions?.length ?? 0, 'session', 'sessions') + (sessionParts ? ',' : '')}
				quiet={sessionParts}
			/>
		{/snippet}
		<SessionsManager />
	</SettingsRow>
</div>
