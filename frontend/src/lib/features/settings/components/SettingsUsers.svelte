<!--
	Settings > Users as two rows that open by themselves: the accounts, with
	role changes, renames, recovery codes, sign-out and delete acting at once
	behind their confirms and each person's quota saving with the page, and
	the default limits, three fields of the download policy whose other
	fields go back as last read.
-->
<script lang="ts">
	import { browser } from '$app/environment';
	import {
		createAdminUserMutation,
		createDeleteUserMutation,
		createRevokeUserSessionsMutation,
		createSetUserDisplayNameMutation,
		createSetUserRoleMutation,
		getAdminUsersQuery,
		type AdminUser
	} from '$lib/features/settings/queries/AdminUsersQueries.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import JellyfinIcon from '$lib/media/icons/JellyfinIcon.svelte';
	import PlexIcon from '$lib/media/icons/PlexIcon.svelte';
	import SettingsImportUsers from '$lib/features/settings/components/SettingsImportUsers.svelte';
	import {
		UserRound,
		Plus,
		Download,
		Eye,
		EyeOff,
		RefreshCw,
		Trash2,
		Mail,
		KeyRound,
		Gauge,
		Copy,
		Check,
		Clock3,
		LogOut,
		PencilLine
	} from 'lucide-svelte';
	import UserQuotaEditor from '$lib/features/settings/components/UserQuotaEditor.svelte';
	import UserLibraryEditor from '$lib/features/settings/components/UserLibraryEditor.svelte';
	import {
		createSaveNewAccountsMutation,
		getNewAccountsQuery
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import UserCustomCssRow from '$lib/features/settings/components/UserCustomCssRow.svelte';
	import {
		getDownloadPolicyQuery,
		createSaveDownloadPolicyMutation
	} from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { SvelteSet } from 'svelte/reactivity';
	import { createPasswordRecoveryCodeMutation } from '$lib/features/auth/queries/AuthMutations.svelte';
	import { getAuthProvidersQuery } from '$lib/features/auth/queries/AuthProvidersQuery.svelte';
	import { getApiUrl } from '$lib/api/api-utils';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import Field from '$lib/ui/Field.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import { confirmDiscard, createSettingsSection, readAgain } from '$lib/ui/settingsSection.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import SettingsPageBar from './SettingsPageBar.svelte';
	import SettingsRow from './SettingsRow.svelte';
	import SettingsValue from './SettingsValue.svelte';
	import { createSettingsPage } from './settingsPage.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import TextField from '$lib/ui/TextField.svelte';

	type UserRecord = AdminUser;

	const settingsPage = createSettingsPage('users');

	const PAGE_SIZE = 20;

	function readPageFromUrl(): number {
		if (!browser) return 1;
		const raw = new URLSearchParams(window.location.search).get('page');
		if (!raw || !/^\d+$/.test(raw)) return 1;
		const parsed = Number.parseInt(raw, 10);
		return Number.isSafeInteger(parsed) && parsed > 1 ? parsed : 1;
	}

	function syncPageUrl(target: number) {
		if (!browser) return;
		const url = new URL(window.location.href);
		if (url.protocol !== 'http:' && url.protocol !== 'https:') return;
		if (target > 1) url.searchParams.set('page', String(target));
		else url.searchParams.delete('page');
		const next = `${url.pathname}${url.search}${url.hash}`;
		const current = `${window.location.pathname}${window.location.search}${window.location.hash}`;
		if (next !== current) window.history.replaceState(window.history.state, '', next);
	}

	let savingRole = $state<string | null>(null);
	let roleError = $state<string | null>(null);
	let page = $state(readPageFromUrl());

	function setPage(target: number) {
		const next = Math.max(1, target);
		page = next;
		syncPageUrl(next);
	}

	$effect(() => {
		if (!browser) return;
		const onPopState = () => {
			page = readPageFromUrl();
		};
		window.addEventListener('popstate', onPopState);
		return () => window.removeEventListener('popstate', onPopState);
	});

	const usersQuery = getAdminUsersQuery(() => ({
		limit: PAGE_SIZE,
		offset: (page - 1) * PAGE_SIZE
	}));
	const setUserRole = createSetUserRoleMutation();
	const setDisplayName = createSetUserDisplayNameMutation();
	let renaming = $state<AdminUser | null>(null);
	// Kept after close so the title holds while the dialog fades out.
	let renamingName = $state('');
	let newDisplayName = $state('');
	let renameError = $state<string | null>(null);
	const canSaveRename = $derived(
		newDisplayName.trim() !== '' && newDisplayName.trim() !== renamingName
	);

	function openRename(user: AdminUser) {
		renaming = user;
		renamingName = user.display_name;
		newDisplayName = user.display_name;
		renameError = null;
	}

	async function saveRename() {
		const user = renaming;
		if (!user || !canSaveRename || setDisplayName.isPending) return;
		renameError = null;
		try {
			await setDisplayName.mutateAsync({ userId: user.id, displayName: newDisplayName });
			renaming = null;
			toastStore.show({ message: 'Name saved', type: 'success' });
		} catch (e) {
			renameError =
				(e instanceof Error ? e.message : (e as { message?: string })?.message) ||
				"Couldn't save the name";
		}
	}
	const createUser = createAdminUserMutation();
	const deleteUser = createDeleteUserMutation();
	const revokeSessions = createRevokeUserSessionsMutation();
	const users = $derived(usersQuery.data?.users ?? []);
	const total = $derived(usersQuery.data?.total ?? 0);
	const loading = $derived(usersQuery.isFetching);
	const error = $derived(usersQuery.isError ? "Couldn't load users" : null);

	let userToDelete = $state<UserRecord | null>(null);
	let deleteOpen = $state(false);

	// With password sign-in off, recovery codes are refused and new accounts sign in by email.
	const providersQuery = getAuthProvidersQuery();
	const passwordLogin = $derived(providersQuery.data?.local ?? true);
	const minPasswordLength = $derived(providersQuery.data?.min_password_length ?? 8);

	const createRecoveryCode = createPasswordRecoveryCodeMutation();
	let recoveryUser = $state<UserRecord | null>(null);
	let recoveryOpen = $state(false);
	let recoveryCode = $state<string | null>(null);
	let recoveryExpiresAt = $state<number | null>(null);
	let recoveryError = $state<string | null>(null);
	let recoveryCopied = $state(false);

	const totalPages = $derived(Math.max(1, Math.ceil(total / PAGE_SIZE)));
	const rangeStart = $derived(total === 0 ? 0 : (page - 1) * PAGE_SIZE + 1);
	const rangeEnd = $derived(Math.min(page * PAGE_SIZE, total));

	$effect(() => {
		if (
			usersQuery.data !== undefined &&
			!usersQuery.isPlaceholderData &&
			totalPages >= 1 &&
			page > totalPages
		) {
			setPage(totalPages);
		}
	});

	let showImport = $state(false);

	// Per-user quotas (CollectionManagement Feature C): rows with the editor open,
	// plus the global defaults every user without an override inherits.
	const quotaOpen = new SvelteSet<string>();
	// The open editors: closing one, or turning the page, asks first while it has edits.
	const quotaEditors: Record<string, UserQuotaEditor | null> = {};
	const libraryEditors: Record<string, UserLibraryEditor | null> = {};
	const quotaForms = (ids: Iterable<string>) =>
		[...ids].flatMap((id) => [quotaEditors[id]?.form, libraryEditors[id]?.form].filter((f) => !!f));
	function toggleQuota(userId: string) {
		if (quotaOpen.has(userId)) confirmDiscard(quotaForms([userId]), () => quotaOpen.delete(userId));
		else quotaOpen.add(userId);
	}

	const policyQuery = getDownloadPolicyQuery();
	const savePolicy = createSaveDownloadPolicyMutation();

	const DEFAULT_LIMITS = [
		'default_request_quota_count',
		'default_request_quota_days',
		'default_storage_quota_gb'
	];
	// The default limits are three fields of the download policy: a save reads
	// the policy again and sends it with only these changed.
	const quotaDefaults = createSettingsSection(policyQuery, savePolicy, {
		split: {
			owns: (field) => DEFAULT_LIMITS.includes(field),
			read: () => readAgain(() => policyQuery.refetch())
		},
		savedMessage: 'Quota defaults saved.',
		// A cleared field saves as off (requests, storage) or the window as stored.
		normalize: (policy) => ({
			...policy,
			default_request_quota_count: policy.default_request_quota_count ?? 0,
			default_request_quota_days:
				policy.default_request_quota_days ?? policyQuery.data?.default_request_quota_days ?? 7,
			default_storage_quota_gb: policy.default_storage_quota_gb ?? 0
		})
	});
	// What a new account starts with; existing accounts keep their own.
	const newAccountsQuery = getNewAccountsQuery();
	const newAccounts = createSettingsSection(newAccountsQuery, createSaveNewAccountsMutation(), {
		savedMessage: 'New account defaults saved.'
	});

	const limits = $derived(policyQuery.data);
	const limitsLine = $derived.by(() => {
		const policy = limits;
		if (!policy) return '';
		const parts = [
			policy.default_request_quota_count > 0
				? `${policy.default_request_quota_count} requests per ${policy.default_request_quota_days} days`
				: null,
			policy.default_storage_quota_gb > 0 ? `${policy.default_storage_quota_gb} GB` : null
		].filter(Boolean);
		return parts.length > 0 ? parts.join(', ') : 'No limits';
	});

	let showCreateForm = $state(false);
	let newName = $state('');
	let newUsername = $state('');
	let newEmail = $state('');
	let newPassword = $state('');
	let newRole = $state<'admin' | 'trusted' | 'user'>('user');
	let showNewPassword = $state(false);
	let creating = $state(false);
	let createError = $state<string | null>(null);
	let createSuccess = $state<string | null>(null);

	function goToPage(target: number) {
		if (target !== page) confirmDiscard(quotaForms(quotaOpen), () => setPage(target));
	}

	function loadUsers(targetPage = page) {
		if (targetPage !== page) goToPage(targetPage);
		else void usersQuery.refetch();
	}

	async function setRole(userId: string, role: 'admin' | 'trusted' | 'user') {
		savingRole = userId;
		roleError = null;
		try {
			await setUserRole.mutateAsync({ userId, role });
		} catch (e: unknown) {
			roleError = (e as { message?: string })?.message ?? 'Could not update role';
		} finally {
			savingRole = null;
		}
	}

	async function handleCreateUser() {
		createError = null;
		createSuccess = null;
		if ([...newPassword].length < minPasswordLength) {
			createError = `Password must be at least ${minPasswordLength} characters`;
			return;
		}
		creating = true;
		try {
			const user = await createUser.mutateAsync({
				display_name: newName,
				username: newUsername,
				email: newEmail || undefined,
				password: newPassword,
				role: newRole
			});
			createSuccess = `Created ${user.display_name}`;
			newName = '';
			newUsername = '';
			newEmail = '';
			newPassword = '';
			newRole = 'user';
			showCreateForm = false;
			// The list is oldest first, so the new account is on the last page.
			goToPage(Math.max(1, Math.ceil(total / PAGE_SIZE)));
		} catch (e: unknown) {
			const msg = (e as { message?: string })?.message;
			createError = msg ?? 'Could not create user';
		} finally {
			creating = false;
		}
	}

	let userToSignOut = $state<UserRecord | null>(null);
	let signOutOpen = $state(false);

	function confirmSignOut(user: UserRecord) {
		userToSignOut = user;
		signOutOpen = true;
	}

	async function handleSignOut() {
		const user = userToSignOut;
		if (!user) return;
		await revokeSessions.mutateAsync(user.id);
		toastStore.show({ message: `Signed out ${user.display_name} everywhere`, type: 'success' });
		userToSignOut = null;
	}

	function confirmDelete(user: UserRecord) {
		userToDelete = user;
		deleteOpen = true;
	}

	// Throws on failure, so the dialog stays open and shows why.
	async function handleDeleteUser() {
		if (!userToDelete) return;
		const wasLastOnPage = users.length === 1 && page > 1;
		try {
			await deleteUser.mutateAsync(userToDelete.id);
		} catch (e: unknown) {
			const msg = (e as { message?: string })?.message;
			throw new Error(msg ?? 'Could not delete user', { cause: e });
		}
		userToDelete = null;
		if (wasLastOnPage) setPage(page - 1);
	}

	function openRecoveryDialog(user: UserRecord) {
		recoveryUser = user;
		recoveryCode = null;
		recoveryExpiresAt = null;
		recoveryError = null;
		recoveryCopied = false;
		createRecoveryCode.reset();
		recoveryOpen = true;
	}

	function closeRecoveryDialog() {
		recoveryOpen = false;
		recoveryUser = null;
		recoveryCode = null;
		recoveryExpiresAt = null;
		recoveryError = null;
		recoveryCopied = false;
		createRecoveryCode.reset();
	}

	async function handleCreateRecoveryCode() {
		if (!recoveryUser) return;
		const requestedUserId = recoveryUser.id;
		recoveryError = null;
		try {
			const result = await createRecoveryCode.mutateAsync(requestedUserId);
			if (recoveryUser?.id !== requestedUserId) return;
			recoveryCode = result.recovery_code;
			recoveryExpiresAt = result.expires_at;
			toastStore.show({ message: 'Recovery code created', type: 'success' });
		} catch (cause: unknown) {
			if (recoveryUser?.id !== requestedUserId) return;
			recoveryError = cause instanceof Error ? cause.message : 'Could not create recovery code';
			toastStore.fromError(cause, 'Could not create recovery code');
		}
	}

	async function copyRecoveryCode() {
		if (!recoveryCode) return;
		try {
			await navigator.clipboard.writeText(recoveryCode);
			recoveryCopied = true;
			setTimeout(() => (recoveryCopied = false), 2000);
		} catch (error) {
			toastStore.fromError(error, 'Could not copy recovery code');
		}
	}

	function recoveryExpiryLabel(value: number | null): string {
		if (value == null) return '';
		// v3 reports expiry as unix seconds.
		const expires = new Date(value * 1000);
		if (Number.isNaN(expires.getTime())) return '15 minutes after creation';
		return expires.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
	}

	const roleOptions: { value: 'admin' | 'trusted' | 'user'; label: string }[] = [
		{ value: 'user', label: 'User' },
		{ value: 'trusted', label: 'Trusted' },
		{ value: 'admin', label: 'Admin' }
	];

	const providerLabel: Record<string, string> = {
		local: 'Email',
		jellyfin: 'Jellyfin',
		plex: 'Plex',
		oidc: 'SSO'
	};
</script>

<div class="flex flex-col gap-4">
	<SettingsPaneHeader page="users" />

	<div class="dn-set-rows">
		<SettingsRow block="accounts" chip={error ? { label: 'Not loaded', tone: 'error' } : null}>
			{#snippet value()}
				<SettingsValue
					loading={!usersQuery.data && !usersQuery.isError}
					failed={!usersQuery.data && usersQuery.isError}
					text={`${total.toLocaleString()} ${total === 1 ? 'person' : 'people'}`}
				/>
			{/snippet}
			<div class="flex flex-wrap items-center gap-2">
				<Button
					variant="outline"
					size="sm"
					icon={Plus}
					aria-expanded={showCreateForm}
					onclick={() => (showCreateForm = !showCreateForm)}
				>
					New user
				</Button>
				<Button variant="outline" size="sm" icon={Download} onclick={() => (showImport = true)}>
					Import
				</Button>
				<IconButton
					icon={RefreshCw}
					label="Refresh"
					{loading}
					onclick={() => void loadUsers(page)}
				/>
			</div>
			<SettingsImportUsers bind:open={showImport} onImported={() => void loadUsers(page)} />

			{#if showCreateForm}
				<section class="rounded-box border border-line bg-base-100 p-4">
					<h4 class="dn-set-kicker mb-2">Create user</h4>
					<form
						onsubmit={(e) => {
							e.preventDefault();
							void handleCreateUser();
						}}
						class="grid grid-cols-1 sm:grid-cols-2 gap-3"
					>
						<TextField
							label="Display name"
							bind:value={newName}
							required
							placeholder="Jane Smith"
						/>
						<TextField
							label="Username"
							bind:value={newUsername}
							required
							placeholder="jane.smith"
						/>
						<TextField
							label="Email (optional)"
							type="email"
							bind:value={newEmail}
							placeholder="jane@example.com"
						/>
						<Field label="Password">
							{#snippet children(control)}
								<div class="join w-full">
									<Input
										{...control}
										label="Password"
										type={showNewPassword ? 'text' : 'password'}
										class="join-item w-full"
										autocomplete="new-password"
										required
										placeholder={`Min. ${minPasswordLength} chars`}
										bind:value={newPassword}
									/>
									<IconButton
										variant="neutral"
										shape="square"
										class="join-item"
										icon={showNewPassword ? EyeOff : Eye}
										label={showNewPassword ? 'Hide password' : 'Show password'}
										onclick={() => (showNewPassword = !showNewPassword)}
									/>
								</div>
							{/snippet}
						</Field>
						<SelectField label="Role" options={roleOptions} bind:value={newRole} />
						{#if !passwordLogin}
							<p class="sm:col-span-2 text-sm text-muted">
								Password sign-in is off. Only single sign-on with a verified email joins this
								account; Plex and Jellyfin make their own.
							</p>
						{/if}
						{#if createError}
							<div class="sm:col-span-2 alert alert-error py-2 text-sm">{createError}</div>
						{/if}
						<div class="sm:col-span-2 flex gap-2 justify-end">
							<Button variant="ghost" size="sm" onclick={() => (showCreateForm = false)}>
								Cancel
							</Button>
							<Button type="submit" variant="primary" size="sm" loading={creating}>Create</Button>
						</div>
					</form>
				</section>
			{/if}

			{#if createSuccess}
				<div class="alert alert-success py-2 text-sm">{createSuccess}</div>
			{/if}

			{#if roleError}
				<div class="alert alert-error py-2 text-sm">{roleError}</div>
			{/if}

			{#if usersQuery.isError && usersQuery.data !== undefined}
				<div
					class="alert alert-error flex flex-wrap items-center justify-between gap-2 py-2 text-sm"
					role="alert"
				>
					<span>Couldn't refresh the user list.</span>
					<Button variant="outline" size="xs" onclick={() => void usersQuery.refetch()}>
						Retry
					</Button>
				</div>
			{/if}

			<QueryBoundary query={usersQuery} what="the user list">
				{#snippet loading()}
					<div class="space-y-2">
						{#each Array(3) as _, i (`user-skel-${i}`)}
							<div class="flex items-center gap-3 px-2 py-3 animate-pulse">
								<div class="w-9 h-9 rounded-full bg-base-300"></div>
								<div class="flex-1">
									<div class="h-3.5 bg-base-300 rounded w-32 mb-1.5"></div>
									<div class="h-3 bg-base-300 rounded w-48"></div>
								</div>
								<div class="h-6 bg-base-300 rounded-full w-16"></div>
							</div>
						{/each}
					</div>
				{/snippet}
				{#snippet children(data)}
					<div class="divide-y divide-line">
						{#each data.users as user (user.id)}
							{@const canRecover = user.providers.includes('local')}
							{@const isSelf = user.id === authStore.user?.id}
							<div class="users-row">
								<div class="users-row__avatar">
									{#if user.avatar_url}
										<img
											src={getApiUrl(user.avatar_url)}
											alt={user.display_name}
											class="h-full w-full object-cover"
										/>
									{:else}
										<UserRound class="h-5 w-5" aria-hidden="true" />
									{/if}
								</div>
								<div class="flex-1 min-w-32">
									<p class="font-bold truncate">{user.display_name}</p>
									<p class="font-mono text-xs text-muted truncate">
										{#if user.username_display ?? user.username}
											@{user.username_display ?? user.username}<span aria-hidden="true">
												&nbsp;·&nbsp;
											</span>
										{/if}
										<span class="uppercase">
											{user.library_mode === 'own'
												? 'Own library'
												: 'Whole library'}{#if user.role === 'user' && user.adds_need_approval}<span
													aria-hidden="true"
												>
													&nbsp;·&nbsp;
												</span>Adds need approval{/if}
										</span>
									</p>
									{#if user.email}
										<p class="text-xs text-muted truncate">{user.email}</p>
									{/if}
								</div>
								{#if user.providers.length > 0}
									<div class="flex items-center gap-1.5 shrink-0">
										{#each user.providers as provider (provider)}
											<div class="tooltip" data-tip={providerLabel[provider] ?? provider}>
												<span class="sr-only">{providerLabel[provider] ?? provider}</span>
												{#if provider === 'jellyfin'}
													<JellyfinIcon class="h-4 w-4 text-info" />
												{:else if provider === 'plex'}
													<PlexIcon class="h-4 w-4 text-plex" />
												{:else if provider === 'oidc'}
													<KeyRound class="h-4 w-4 text-muted" aria-hidden="true" />
												{:else}
													<Mail class="h-4 w-4 text-muted" aria-hidden="true" />
												{/if}
											</div>
										{/each}
									</div>
								{/if}
								<div
									class="flex w-full flex-wrap items-center justify-start gap-2 max-sm:pl-13 sm:w-auto sm:shrink-0 sm:justify-end"
								>
									{#if savingRole === user.id}
										<span class="loading loading-spinner loading-xs"></span>
									{:else}
										<SelectField
											bare
											size="sm"
											label="Change role"
											class="w-28 shrink-0"
											options={roleOptions}
											bind:value={
												() => user.role as 'admin' | 'trusted' | 'user',
												(next) => void setRole(user.id, next)
											}
										/>
									{/if}
									<div class="flex items-center gap-2 max-sm:w-full max-sm:justify-between">
										<IconButton
											size="sm"
											icon={PencilLine}
											label={`Rename ${user.display_name}`}
											onclick={() => openRename(user)}
										/>
										<IconButton
											size="sm"
											icon={Gauge}
											label="Library, quota and custom CSS"
											active={quotaOpen.has(user.id)}
											aria-expanded={quotaOpen.has(user.id)}
											onclick={() => toggleQuota(user.id)}
										/>
										{#if passwordLogin}
											<span
												title={canRecover
													? undefined
													: 'This account does not have a local password'}
											>
												<IconButton
													size="sm"
													icon={KeyRound}
													label={`Create recovery code for ${user.display_name}`}
													disabled={!canRecover}
													onclick={() => openRecoveryDialog(user)}
												/>
											</span>
										{/if}
										<span title={isSelf ? 'Sign yourself out from your profile' : undefined}>
											<IconButton
												size="sm"
												icon={LogOut}
												label="Sign out everywhere"
												disabled={isSelf}
												onclick={() => confirmSignOut(user)}
											/>
										</span>
										<span title={isSelf ? 'You cannot delete your own account' : undefined}>
											<IconButton
												size="sm"
												variant="danger-ghost"
												icon={Trash2}
												label="Delete user"
												disabled={isSelf}
												onclick={() => confirmDelete(user)}
											/>
										</span>
									</div>
								</div>
							</div>
							{#if quotaOpen.has(user.id)}
								<div
									class="mb-3 flex flex-col divide-y divide-line rounded-box border border-line bg-base-100 px-4 py-1"
								>
									<UserLibraryEditor bind:this={libraryEditors[user.id]} {user} />
									<UserQuotaEditor
										bind:this={quotaEditors[user.id]}
										userId={user.id}
										displayName={user.display_name}
									/>
									<UserCustomCssRow userId={user.id} displayName={user.display_name} />
								</div>
							{/if}
						{/each}
					</div>
				{/snippet}
			</QueryBoundary>

			{#if total > PAGE_SIZE}
				<div class="flex items-center justify-between">
					<Button
						variant="outline"
						size="sm"
						disabled={page === 1 || loading}
						onclick={() => void loadUsers(page - 1)}
					>
						Previous
					</Button>
					<span class="text-sm tabular-nums text-muted">
						Showing {rangeStart}-{rangeEnd} of {total} users (page {page} of {totalPages})
					</span>
					<Button
						variant="outline"
						size="sm"
						disabled={page >= totalPages || loading}
						onclick={() => void loadUsers(page + 1)}
					>
						Next
					</Button>
				</div>
			{/if}

			<p class="text-sm text-muted">
				<strong class="text-base-content">Admin</strong>: everything, approves requests, manages
				people. <strong class="text-base-content">Trusted</strong>: requests go through without
				approval. <strong class="text-base-content">User</strong>: requests wait for an admin.
			</p>
		</SettingsRow>
		<SettingsRow block="new-accounts">
			{#snippet value()}
				<SettingsValue
					loading={!newAccountsQuery.data && !newAccountsQuery.isError}
					failed={!newAccountsQuery.data && newAccountsQuery.isError}
					text={newAccountsQuery.data?.library_mode === 'whole' ? 'Whole library' : 'Own library'}
					quiet={newAccountsQuery.data?.adds_need_approval
						? 'adds need approval'
						: 'adds are instant'}
				/>
			{/snippet}
			<QueryBoundary query={newAccounts} what="the new account defaults">
				{#snippet children(draft)}
					<div class="space-y-1">
						<p class="text-sm font-semibold">New accounts start with</p>
						<SegmentedChoice
							label="New accounts start with"
							size="sm"
							options={[
								{ value: 'own', label: 'Own library' },
								{ value: 'whole', label: 'Whole library' }
							]}
							bind:value={draft.library_mode}
						/>
						<p class="text-xs text-muted">Doesn't change existing accounts.</p>
					</div>
					<ToggleRow
						label="New accounts' adds need approval"
						description="Off: their adds are instant."
						bind:checked={draft.adds_need_approval}
					/>
					<SaveBar {...newAccounts.bar} />
				{/snippet}
			</QueryBoundary>
		</SettingsRow>
		<SettingsRow block="default-limits">
			{#snippet value()}
				<SettingsValue
					loading={!limits && !policyQuery.isError}
					failed={!limits && policyQuery.isError}
					text={limitsLine}
					quiet="for plain users without their own"
				/>
			{/snippet}
			<p class="text-sm text-muted">
				Admins and trusted people are exempt. 0 means no limit. Requests count over a rolling
				window; storage counts each person's own downloads.
			</p>
			<QueryBoundary query={quotaDefaults} what="the quota defaults">
				{#snippet children(draft)}
					<div class="flex flex-wrap items-start gap-2">
						<Field
							label="Requests"
							error={quotaDefaults.fieldError('default_request_quota_count', 'Requests')}
						>
							{#snippet children(control)}
								<Input
									{...control}
									label="Requests"
									type="number"
									size="sm"
									min="0"
									class="w-24"
									bind:value={draft.default_request_quota_count}
								/>
							{/snippet}
						</Field>
						<Field
							label="Window (days)"
							error={quotaDefaults.fieldError('default_request_quota_days', 'Window')}
						>
							{#snippet children(control)}
								<Input
									{...control}
									label="Window (days)"
									type="number"
									size="sm"
									min="1"
									class="w-24"
									bind:value={draft.default_request_quota_days}
								/>
							{/snippet}
						</Field>
						<Field
							label="Storage (GB)"
							error={quotaDefaults.fieldError('default_storage_quota_gb', 'Storage')}
						>
							{#snippet children(control)}
								<Input
									{...control}
									label="Storage (GB)"
									type="number"
									size="sm"
									min="0"
									class="w-28"
									bind:value={draft.default_storage_quota_gb}
								/>
							{/snippet}
						</Field>
					</div>
					<SaveBar {...quotaDefaults.bar} saveLabel="Save defaults" />
				{/snippet}
			</QueryBoundary>
		</SettingsRow>
	</div>

	<SettingsPageBar page={settingsPage} />
</div>

<ConfirmDialog
	bind:open={deleteOpen}
	title="Delete user"
	confirmLabel="Delete"
	tone="danger"
	onconfirm={handleDeleteUser}
	oncancel={() => (userToDelete = null)}
>
	<p class="text-muted">
		Delete <span class="font-semibold text-base-content">{userToDelete?.display_name}</span>? This
		permanently removes their account, login methods, sessions, play history and playlists, public
		ones included. This cannot be undone.
	</p>
</ConfirmDialog>

<ConfirmDialog
	bind:open={signOutOpen}
	title="Sign out everywhere?"
	confirmLabel="Sign out"
	tone="danger"
	onconfirm={handleSignOut}
	oncancel={() => (userToSignOut = null)}
>
	<p class="text-muted">
		Signs <span class="font-semibold text-base-content">{userToSignOut?.display_name}</span> out of every
		browser and device. Their app passwords keep working.
	</p>
</ConfirmDialog>

<Modal
	bind:open={() => renaming !== null, (open) => (open ? undefined : (renaming = null))}
	title={`Rename ${renamingName}`}
	description="Shown when someone shares a playlist. They can change it in Profile."
	dismissible={!setDisplayName.isPending}
>
	<form
		id="rename-user"
		onsubmit={(event) => {
			event.preventDefault();
			void saveRename();
		}}
	>
		<TextField
			label="Display name"
			bind:value={
				() => newDisplayName,
				(value) => {
					newDisplayName = value;
					renameError = null;
				}
			}
			maxlength={64}
			error={renameError}
		/>
	</form>
	{#snippet actions()}
		<Button variant="ghost" disabled={setDisplayName.isPending} onclick={() => (renaming = null)}>
			Cancel
		</Button>
		<Button
			variant="primary"
			type="submit"
			form="rename-user"
			loading={setDisplayName.isPending}
			disabled={!canSaveRename}
		>
			Save
		</Button>
	{/snippet}
</Modal>

<Modal
	bind:open={recoveryOpen}
	title={recoveryCode ? 'Recovery code ready' : 'Create recovery code'}
	description={recoveryCode ? `For ${recoveryUser?.display_name}` : undefined}
	dismissible={!createRecoveryCode.isPending}
	onclose={closeRecoveryDialog}
>
	{#if recoveryCode}
		<div class="space-y-4">
			<p class="text-sm leading-relaxed text-muted">
				Share this code privately. It can be used once and will not be shown again after you close
				this window.
			</p>
			<div class="rounded-box border border-line bg-base-100 p-4 text-center">
				<code class="block break-all font-mono text-lg font-semibold tracking-wider text-primary">
					{recoveryCode}
				</code>
				<Button
					variant="outline"
					size="sm"
					class="mx-auto mt-2"
					icon={recoveryCopied ? Check : Copy}
					onclick={() => void copyRecoveryCode()}
				>
					{recoveryCopied ? 'Copied' : 'Copy code'}
				</Button>
			</div>
			<div class="flex items-center gap-2 text-xs text-muted">
				<Clock3 class="h-4 w-4 text-muted" aria-hidden="true" />
				Expires at {recoveryExpiryLabel(recoveryExpiresAt)}. Creating another code will replace this
				one.
			</div>
		</div>
	{:else}
		<p class="text-sm leading-relaxed text-muted">
			Create a 15-minute, single-use code for
			<span class="font-semibold text-base-content">{recoveryUser?.display_name}</span>? Their
			current password remains valid until the code is used.
		</p>

		{#if recoveryError}
			<div class="alert alert-error mt-4 py-2 text-sm" role="alert">{recoveryError}</div>
		{/if}
	{/if}

	{#snippet actions()}
		{#if recoveryCode}
			<Button variant="primary" onclick={closeRecoveryDialog}>Done</Button>
		{:else}
			<Button variant="ghost" onclick={closeRecoveryDialog} disabled={createRecoveryCode.isPending}>
				Cancel
			</Button>
			<Button
				variant="primary"
				loading={createRecoveryCode.isPending}
				onclick={() => void handleCreateRecoveryCode()}
			>
				Create code
			</Button>
		{/if}
	{/snippet}
</Modal>

<style>
	.users-row {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.75rem;
		padding: 0.875rem 0.5rem;
	}
	.users-row__avatar {
		display: flex;
		flex: none;
		align-items: center;
		justify-content: center;
		width: 2.5rem;
		height: 2.5rem;
		overflow: hidden;
		border: 2px solid var(--dn-title);
		border-radius: 9999px;
		color: var(--dn-title);
	}
</style>
