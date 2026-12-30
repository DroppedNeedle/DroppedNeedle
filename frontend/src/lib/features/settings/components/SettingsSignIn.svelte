<!--
	Settings > Sign-in and access as folded rows with one save for the page:
	password rules, single sign-on, who may download library files, and share
	links. Passwords and Library downloads are one form over the security
	record, whose HTTPS and content policy fields are on Network; Share links
	is a form over the Connect Apps record, whose protocols are on Apps and
	keys. Each sends the other page's fields as last read.
-->
<script lang="ts">
	import { CircleAlert, CircleCheck, FolderSearch, RotateCcw, TriangleAlert } from 'lucide-svelte';
	import { v3 } from '$lib/api/v3/endpoint';
	import {
		createSaveOidcSettingsMutation,
		createVerifyHibpMutation,
		createVerifyOidcMutation,
		getOidcSettingsQuery,
		type SecuritySettings
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Field from '$lib/ui/Field.svelte';
	import Input from '$lib/ui/Input.svelte';
	import ListField from '$lib/ui/ListField.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import RadioCards from '$lib/ui/RadioCards.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import ToggleSection from '$lib/ui/ToggleSection.svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import SettingsPageBar from './SettingsPageBar.svelte';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import SettingsRow from './SettingsRow.svelte';
	import SettingsValue from './SettingsValue.svelte';
	import { createSettingsPage } from './settingsPage.svelte';
	import {
		createConnectAppsForm,
		createSecurityForm,
		isValidMinPasswordLength,
		SECURITY_DEFAULTS,
		SHARE_FIELDS,
		SIGN_IN_FIELDS
	} from './splitRecords.svelte';

	const page = createSettingsPage('sign-in');
	const security = createSecurityForm(SIGN_IN_FIELDS);
	const shares = createConnectAppsForm(SHARE_FIELDS);
	const verifyOidc = createVerifyOidcMutation();
	const MAX_ROLE_GROUPS = 50;
	const ROLE_MAPPING_FIELDS = [
		['role_claim', 'Claim path'],
		['trusted_groups', 'Trusted groups'],
		['admin_groups', 'Admin groups'],
		['role_mapping_enabled', 'Map roles from SSO'],
		['role_sync_on_login', 'Update role on every sign-in']
	] as const;

	function cleanGroups(groups: string[]): string[] {
		const out: string[] = [];
		for (const group of groups) {
			const trimmed = group.trim();
			if (trimmed && !out.includes(trimmed)) out.push(trimmed);
		}
		return out;
	}

	const oidc = createSettingsSection(getOidcSettingsQuery(), createSaveOidcSettingsMutation(), {
		rowOf: () => 'single-sign-on',
		normalize: (draft) => ({
			...draft,
			role_claim: draft.role_claim.trim(),
			trusted_groups: cleanGroups(draft.trusted_groups),
			admin_groups: cleanGroups(draft.admin_groups)
		}),
		test: async (draft) => {
			if (!draft.issuer) return { passed: false, message: 'Add the issuer URL first.' };
			const result = await verifyOidc.mutateAsync(draft);
			return { passed: result.valid, message: result.message };
		}
	});

	const MIN_PASSWORD_LENGTH_PRESETS = [6, 8, 12, 16];
	const DOWNLOAD_ACCESS = [
		{ value: 'everyone', label: 'Everyone', description: 'Anyone signed in. The default.' },
		{
			value: 'trusted',
			label: 'Trusted users and admins',
			description: 'Plain users can stream, not download.'
		},
		{ value: 'admin', label: 'Admins only', description: 'Only admins can download.' }
	] as const;

	// PKCE lets public clients sign in without a client secret, so only the ID
	// and redirect URI unlock the switch, after a passed Test unless it is on.
	const hasOidcCredentials = $derived(
		Boolean(oidc.draft?.client_id) && Boolean(oidc.draft?.redirect_uri)
	);
	const oidcLocked = $derived(!oidc.testPassed && !oidc.saved?.enabled);
	const oidcCallbackPath = v3('/api/v3/auth/oidc/callback');
	const collapsedRoleMappingError = $derived.by(() => {
		let refused: string | null = null;
		for (const [field, label] of ROLE_MAPPING_FIELDS) {
			const reason = oidc.fieldError(field, label);
			if (reason && !refused) refused = `${label}: ${reason}`;
		}
		return oidc.draft?.role_mapping_enabled ? null : refused;
	});

	let oidcCopyOpen = $state(false);
	let oidcCopySeeded = false;
	$effect(() => {
		if (!oidcCopySeeded && oidc.saved) {
			oidcCopySeeded = true;
			if (oidc.saved.login_button_label.trim() || oidc.saved.login_description.trim()) {
				oidcCopyOpen = true;
			}
		}
	});
	$effect(() => {
		if (oidc.fieldError('login_button_label') || oidc.fieldError('login_description')) {
			oidcCopyOpen = true;
		}
	});

	const verifyHibp = createVerifyHibpMutation();
	let verifying = $state(false);
	let verifyResult = $state<{ valid: boolean; message: string } | null>(null);

	async function verifyLocalFile(draft: SecuritySettings) {
		verifying = true;
		verifyResult = null;
		try {
			verifyResult = await verifyHibp.mutateAsync($state.snapshot(draft));
		} catch (e: unknown) {
			verifyResult = {
				valid: false,
				message: (e as { message?: string })?.message ?? 'Verification failed'
			};
		} finally {
			verifying = false;
		}
	}

	function resetPasswords(draft: SecuritySettings) {
		draft.min_password_length = SECURITY_DEFAULTS.min_password_length;
		draft.hibp_check = SECURITY_DEFAULTS.hibp_check;
		draft.hibp_local_path = SECURITY_DEFAULTS.hibp_local_path;
	}

	const saved = $derived(security.saved);
	const weaker = $derived(saved ? saved.min_password_length < 8 || !saved.hibp_check : false);
	const NOT_LOADED = { label: 'Not loaded', tone: 'error' } as const;
</script>

<div class="flex flex-col gap-4">
	<SettingsPaneHeader page="sign-in" />

	<div class="dn-set-rows">
		<SettingsRow
			block="passwords"
			chip={weaker
				? { label: 'Weaker', tone: 'warning' }
				: !saved && security.isError
					? NOT_LOADED
					: null}
		>
			{#snippet value()}
				<SettingsValue
					loading={!saved}
					failed={!saved && security.isError}
					text={saved ? `At least ${saved.min_password_length} characters` : ''}
					quiet={saved
						? saved.hibp_check
							? 'checked for known leaks'
							: 'not checked for leaks'
						: undefined}
				/>
			{/snippet}
			<QueryBoundary query={security} what="the password rules">
				{#snippet children(draft)}
					<div class="flex flex-col gap-4">
						<Field
							label="Minimum password length"
							help="From 4 to 64. Existing passwords keep working."
							error={isValidMinPasswordLength(draft.min_password_length)
								? security.fieldError('min_password_length', 'Minimum password length')
								: 'Must be a whole number between 4 and 64.'}
						>
							{#snippet children(control)}
								<div class="flex flex-wrap items-center gap-2">
									<Input
										{...control}
										label="Minimum password length"
										type="number"
										min="4"
										max="64"
										step="1"
										class="w-28"
										bind:value={draft.min_password_length}
									/>
									<div class="flex flex-wrap gap-1.5">
										{#each MIN_PASSWORD_LENGTH_PRESETS as preset (preset)}
											<Button
												size="xs"
												variant="outline"
												active={draft.min_password_length === preset}
												aria-pressed={draft.min_password_length === preset}
												onclick={() => (draft.min_password_length = preset)}
											>
												{preset}
											</Button>
										{/each}
									</div>
								</div>
							{/snippet}
						</Field>
						{#if isValidMinPasswordLength(draft.min_password_length) && draft.min_password_length < 8}
							<Card variant="note" tone="warning" padding="sm">
								<p class="flex items-start gap-2 text-sm">
									<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
									<span>
										Passwords under 8 characters are easier to guess. Keep this to private networks.
									</span>
								</p>
							</Card>
						{/if}

						<ToggleRow
							label="Check passwords against Have I Been Pwned"
							description="Refuses passwords seen in known leaks. Only the first 5 characters of a hash are sent, never the password."
							bind:checked={draft.hibp_check}
						/>
						{#if !draft.hibp_check}
							<Card variant="note" tone="warning" padding="sm">
								<p class="flex items-start gap-2 text-sm">
									<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
									<span>
										Off lets people pick passwords from known leaks. Only for offline installs.
									</span>
								</p>
							</Card>
						{:else}
							<details
								class="dn-set-details"
								open={Boolean(draft.hibp_local_path.trim()) ||
									Boolean(security.fieldError('hibp_local_path'))}
							>
								<summary>
									Use a local copy of the leak list{draft.hibp_local_path.trim() ? ': on' : ''}
								</summary>
								<div class="flex flex-col gap-2">
									<Field
										label="Local database path (optional)"
										error={security.fieldError('hibp_local_path', 'Local database path')}
									>
										{#snippet children(control)}
											<div class="flex gap-2">
												<Input
													{...control}
													label="Local database path (optional)"
													mono
													class="w-full"
													placeholder="/data/pwned-passwords-sha1-ordered-by-hash-v8.txt"
													bind:value={draft.hibp_local_path}
													oninput={() => (verifyResult = null)}
												/>
												<Button
													variant="ghost"
													icon={FolderSearch}
													class="shrink-0"
													loading={verifying}
													disabled={!draft.hibp_local_path.trim()}
													onclick={() => void verifyLocalFile(draft)}
												>
													Verify
												</Button>
											</div>
										{/snippet}
									</Field>
									<p class="text-xs text-muted">
										The
										<a
											href={outsideLink('https://haveibeenpwned.com/Passwords')}
											target="_blank"
											rel="noopener noreferrer"
											class="link link-primary"
										>
											Pwned Passwords file
										</a>, ordered by hash. Checked instead of going online. If the file is missing,
										nothing is checked.
									</p>
									{#if verifyResult}
										<p
											class="flex items-center gap-1.5 text-sm"
											class:text-success={verifyResult.valid}
											class:text-error={!verifyResult.valid}
											role="status"
										>
											{#if verifyResult.valid}
												<CircleCheck class="size-4 shrink-0" aria-hidden="true" />
											{:else}
												<CircleAlert class="size-4 shrink-0" aria-hidden="true" />
											{/if}
											{verifyResult.message}
										</p>
									{/if}
								</div>
							</details>
						{/if}
						<div>
							<Button
								variant="ghost"
								size="sm"
								icon={RotateCcw}
								onclick={() => resetPasswords(draft)}
								disabled={security.saving}
							>
								Reset to defaults
							</Button>
						</div>
						<SaveBar {...security.bar} />
					</div>
				{/snippet}
			</QueryBoundary>
		</SettingsRow>
		<SettingsRow
			block="single-sign-on"
			chip={oidc.saved
				? oidc.saved.enabled
					? { label: 'On', tone: 'success' }
					: oidc.saved.issuer.trim()
						? { label: 'Off', tone: 'neutral' }
						: { label: 'Not set up', tone: 'neutral' }
				: oidc.isError
					? NOT_LOADED
					: null}
		>
			{#snippet value()}
				<SettingsValue
					loading={!oidc.saved && !oidc.isError}
					failed={!oidc.saved && oidc.isError}
					text="OpenID Connect"
					quiet={oidc.saved?.enabled
						? oidc.saved.auto_redirect
							? 'goes straight to SSO'
							: oidc.saved.issuer
						: undefined}
				/>
			{/snippet}
			<QueryBoundary query={oidc} what="the single sign-on settings">
				{#snippet children(draft)}
					<div class="flex flex-col gap-4">
						<TextField
							label="Issuer URL"
							type="url"
							mono
							placeholder="https://accounts.example.com"
							help="Your provider's base address. It must serve /.well-known/openid-configuration."
							bind:value={draft.issuer}
							error={oidc.fieldError('issuer', 'Issuer URL')}
						/>
						<div class="grid gap-4 md:grid-cols-2">
							<TextField
								label="Client ID"
								mono
								bind:value={draft.client_id}
								error={oidc.fieldError('client_id', 'Client ID')}
							/>
							<SecretField
								label="Client secret"
								mask={SECRET_MASK}
								help="Optional: leave blank for public (PKCE) clients."
								bind:value={draft.client_secret}
								error={oidc.fieldError('client_secret', 'Client secret')}
							/>
						</div>
						<TextField
							label="Redirect URI"
							type="url"
							mono
							placeholder={`https://droppedneedle.example.com${oidcCallbackPath}`}
							help={`Ends in ${oidcCallbackPath}, the server's address, not a page. Register this exact address with your provider.`}
							bind:value={draft.redirect_uri}
							error={oidc.fieldError('redirect_uri', 'Redirect URI')}
						/>
						<TextField
							label="Scopes"
							mono
							placeholder="openid email profile"
							bind:value={draft.scopes}
							error={oidc.fieldError('scopes', 'Scopes')}
						/>
						{#if oidc.bar.joined}<SaveBar {...oidc.bar} testLabel="Test connection" />{/if}
						<ToggleRow
							label="Allow login with SSO"
							description={!hasOidcCredentials
								? 'Enter a client ID and redirect URI first.'
								: oidcLocked
									? 'Test the connection first.'
									: 'People sign in with this provider.'}
							bind:checked={draft.enabled}
							disabled={!hasOidcCredentials || oidcLocked}
						/>
						<ToggleRow
							label="Go straight to SSO"
							description="Skips the sign-in page. /login?local still shows it."
							bind:checked={draft.auto_redirect}
							disabled={!draft.enabled}
						/>
						<details class="dn-set-details" bind:open={oidcCopyOpen}>
							<summary>
								Sign-in page text{draft.login_button_label.trim() || draft.login_description.trim()
									? ': custom'
									: ''}
							</summary>
							<div class="flex flex-col gap-3">
								<TextField
									label="Button label"
									placeholder="Continue with SSO"
									maxlength={60}
									help="Shown on the sign-in button. Leave blank for the default."
									bind:value={draft.login_button_label}
									error={oidc.fieldError('login_button_label', 'Button label')}
								/>
								<TextField
									label="Intro text"
									placeholder="Sign in using your organisation's single sign-on provider."
									maxlength={200}
									help="Shown above the sign-in button. Leave blank for the default."
									bind:value={draft.login_description}
									error={oidc.fieldError('login_description', 'Intro text')}
								/>
							</div>
						</details>
						<ToggleSection
							title="Map roles from SSO"
							headingLevel={4}
							summary="Off"
							description={draft.role_sync_on_login ? 'On - every sign-in' : 'On - first sign-in'}
							disabled={!draft.enabled}
							disabledReason="Turn on Allow login with SSO first."
							error={collapsedRoleMappingError}
							bind:checked={draft.role_mapping_enabled}
						>
							<TextField
								label="Claim path"
								mono
								placeholder="groups"
								maxlength={128}
								help="Claim name or dot-separated path (for example groups, or realm_access.roles for Keycloak). For Authelia or Pocket ID, add groups to Scopes above."
								disabled={!draft.enabled}
								bind:value={draft.role_claim}
								error={oidc.fieldError('role_claim', 'Claim path')}
							/>
							<ListField
								label="Trusted groups"
								itemLabel="Trusted group"
								addLabel="Add a group"
								max={MAX_ROLE_GROUPS}
								mono
								placeholder="dn-trusted"
								help="Exact group names (spaces and commas supported). Leave blank to skip automatic trusted role."
								disabled={!draft.enabled}
								bind:values={draft.trusted_groups}
								error={oidc.fieldError('trusted_groups', 'Trusted groups')}
							/>
							<ListField
								label="Admin groups"
								itemLabel="Admin group"
								addLabel="Add a group"
								max={MAX_ROLE_GROUPS}
								mono
								placeholder="dn-admins"
								help="Takes precedence over trusted. Leave blank to keep admin promotion manual."
								disabled={!draft.enabled}
								bind:values={draft.admin_groups}
								error={oidc.fieldError('admin_groups', 'Admin groups')}
							/>
							<ToggleRow
								label="Update role on every sign-in"
								description="Off sets the role on first sign-in only. On keeps roles synced from SSO; the last admin is never demoted."
								disabled={!draft.enabled}
								bind:checked={draft.role_sync_on_login}
							/>
						</ToggleSection>
						{#if !oidc.bar.joined}<SaveBar {...oidc.bar} testLabel="Test connection" />{/if}
					</div>
				{/snippet}
			</QueryBoundary>
		</SettingsRow>
	</div>

	<div class="dn-set-rows">
		<SettingsRow block="library-downloads">
			{#snippet value()}
				<SettingsValue
					loading={!saved && !security.isError}
					failed={!saved && security.isError}
					text={DOWNLOAD_ACCESS.find((option) => option.value === saved?.library_download_access)
						?.label}
					quiet="can download files"
				/>
			{/snippet}
			<QueryBoundary query={security} what="who may download">
				{#snippet children(draft)}
					<p class="text-sm text-muted">
						Files and whole albums, here, in apps and from download links. Streaming is never
						limited.
					</p>
					<RadioCards
						label="Who can download"
						class="sm:grid-cols-3"
						options={[...DOWNLOAD_ACCESS]}
						bind:value={draft.library_download_access}
					/>
				{/snippet}
			</QueryBoundary>
		</SettingsRow>
		<SettingsRow block="share-links">
			{#snippet value()}
				{@const s = shares.saved}
				<SettingsValue
					loading={!s && !shares.isError}
					failed={!s && shares.isError}
					text={s?.shares_enabled ? 'On' : 'Off'}
					quiet={s?.shares_enabled ? `links last up to ${s.share_max_days} days` : undefined}
				/>
			{/snippet}
			<QueryBoundary query={shares} what="the share link settings">
				{#snippet children(draft)}
					<ToggleRow
						label="Share links"
						description="Admins and trusted users can send a link anyone can play until it expires, or let guests into their Jam."
						bind:checked={draft.shares_enabled}
						reserveControl
					>
						{#snippet control()}
							{#if draft.shares_enabled}
								<span class="text-xs text-muted">Longest a link lasts</span>
								<div class="w-32 shrink-0">
									<NumberField
										bare
										size="sm"
										label="Longest a link lasts"
										unit="days"
										min={1}
										max={3650}
										bind:value={draft.share_max_days}
										error={shares.fieldError('share_max_days', 'Longest a link lasts')}
									/>
								</div>
							{/if}
							{#if shares.fieldError('share_max_days', 'Longest a link lasts')}
								<p class="w-full text-sm text-error" role="alert">
									{shares.fieldError('share_max_days', 'Longest a link lasts')}
								</p>
							{/if}
						{/snippet}
					</ToggleRow>
					{#if draft.shares_enabled}
						<ToggleRow
							label="Save to a music service"
							description="Album and playlist share pages offer to save the songs to Spotify, Apple Music, YouTube Music and more. A press sends the songs' titles, artists, albums and ISRCs to Soundiiz, a separate service, and opens it there."
							bind:checked={draft.share_saves_enabled}
						/>
					{/if}
				{/snippet}
			</QueryBoundary>
		</SettingsRow>
	</div>

	<SettingsPageBar {page} />
</div>
