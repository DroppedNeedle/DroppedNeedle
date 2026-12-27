<!--
	The Plex connection, setup first: address and token (or Sign in with
	Plex), the music libraries, Test, then the two switches, locked until a
	Test passes unless already on. The Plex row on Settings > Services.
-->
<script lang="ts">
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import { onDestroy } from 'svelte';
	import { fetchPlexLibraries } from '$lib/features/settings/queries/plex.svelte';
	import { pollPlexFlow, startPlexFlow } from '$lib/features/settings/queries/plex.svelte';
	import {
		createSavePlexSettingsMutation,
		createVerifyPlexMutation,
		getPlexSettingsQuery,
		type PlexSettings
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import type { components } from '$lib/api/v3/openapi';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { outsideLink } from '$lib/ui/outsideLink';

	type PlexLibrarySection = components['schemas']['PlexLibrarySectionInfo'];

	let oauthPending = $state(false);
	let oauthUrl = $state<string | null>(null);
	let oauthError = $state<string | null>(null);
	let libraries = $state<PlexLibrarySection[]>([]);
	let loadingLibraries = $state(false);
	let librariesError = $state<string | null>(null);

	function isValidPlexUrl(raw: string): boolean {
		const trimmed = raw.trim();
		if (
			!trimmed ||
			/[\s\p{Cc}]/u.test(trimmed) ||
			trimmed.includes('@') ||
			trimmed.includes('?') ||
			trimmed.includes('#') ||
			(!trimmed.startsWith('http://') && !trimmed.startsWith('https://'))
		) {
			return false;
		}
		try {
			const url = new URL(trimmed);
			return (
				url.hostname.length > 0 &&
				url.username === '' &&
				url.password === '' &&
				url.search === '' &&
				url.hash === ''
			);
		} catch {
			return false;
		}
	}

	const verify = createVerifyPlexMutation();

	const section = createSettingsSection(getPlexSettingsQuery(), createSavePlexSettingsMutation(), {
		refreshIntegration: true,
		test: async (draft) => {
			if (!draft.plex_url.trim() || !draft.plex_token.trim()) {
				return { passed: false, message: 'Add the URL and token first.' };
			}
			const result = await verify.mutateAsync(draft);
			if (result.valid) {
				libraries = result.libraries ?? [];
				const found = new Set(libraries.map((library) => library.key));
				draft.music_library_ids = (draft.music_library_ids ?? []).filter((id) => found.has(id));
			}
			return { passed: result.valid, message: result.message };
		}
	});

	const hasCredentials = $derived(
		Boolean(
			section.draft && isValidPlexUrl(section.draft.plex_url) && section.draft.plex_token.trim()
		)
	);

	// The switches stay locked until a test passes, unless already on.
	// Allow login with Plex also requires a valid URL and non-blank token to
	// turn on, while staying enabled when on so an incomplete row can be turned off.
	const enableLocked = $derived(!section.testPassed && !section.saved?.enabled);
	const loginLocked = $derived(
		!section.draft?.login_enabled &&
			(!hasCredentials || (!section.testPassed && !section.saved?.login_enabled))
	);

	async function startOAuth() {
		oauthPending = true;
		oauthUrl = null;
		oauthError = null;
		try {
			const res = await startPlexFlow('connect');
			const href = outsideLink(res.authorize_url);
			if (!href) {
				oauthPending = false;
				oauthError = 'Plex returned an invalid sign-in link.';
				return;
			}
			oauthUrl = href;
			window.open(href, '_blank', 'noopener,noreferrer');
			await pollForToken(res.pin_id);
		} catch (error) {
			oauthPending = false;
			oauthError = "Couldn't start Plex sign-in. Try again.";
			toastStore.fromError(error, oauthError);
		}
	}

	async function pollForToken(pinId: number) {
		const maxAttempts = 60;
		for (let i = 0; i < maxAttempts; i++) {
			await new Promise((r) => setTimeout(r, 3000));
			if (!oauthPending) return;
			try {
				const res = await pollPlexFlow('connect', pinId);
				if (!oauthPending) return;
				if (res.completed && res.auth_token) {
					if (section.draft) section.draft.plex_token = res.auth_token;
					oauthPending = false;
					oauthUrl = null;
					oauthError = null;
					await section.test();
					return;
				}
			} catch (error) {
				if (!oauthPending) return;
				oauthPending = false;
				oauthUrl = null;
				oauthError = "Couldn't finish Plex sign-in. Try again.";
				toastStore.fromError(error, oauthError);
				return;
			}
		}
		if (!oauthPending) return;
		oauthPending = false;
		oauthUrl = null;
		oauthError = 'Plex sign-in timed out. Try again.';
	}

	function cancelOAuth() {
		oauthPending = false;
		oauthUrl = null;
		oauthError = null;
	}

	async function fetchLibraries() {
		loadingLibraries = true;
		librariesError = null;
		try {
			libraries = await fetchPlexLibraries();
		} catch (error) {
			libraries = [];
			librariesError = "Couldn't load Plex libraries. Try again.";
			toastStore.fromError(error, librariesError);
		}
		loadingLibraries = false;
	}

	// A saved connection lists its libraries once, when the settings arrive.
	let librariesAsked = false;
	$effect(() => {
		const saved = section.saved;
		if (!saved || librariesAsked) return;
		librariesAsked = true;
		if (isValidPlexUrl(saved.plex_url) && saved.plex_token.trim()) void fetchLibraries();
	});

	function toggleLibrary(draft: PlexSettings, key: string) {
		const ids = draft.music_library_ids ?? [];
		draft.music_library_ids = ids.includes(key) ? ids.filter((k) => k !== key) : [...ids, key];
	}

	onDestroy(() => {
		oauthPending = false;
	});
</script>

{#snippet switches(draft: PlexSettings)}
	<ToggleRow
		label="Use Plex"
		description={!draft.music_library_ids?.length
			? 'Select at least one music library.'
			: enableLocked
				? 'Test the connection first.'
				: 'Browse and play your Plex music here.'}
		bind:checked={draft.enabled}
		disabled={enableLocked || !draft.music_library_ids?.length}
	/>
	<ToggleRow
		label="Allow login with Plex"
		description={draft.login_enabled && !hasCredentials
			? 'Needs a valid Plex URL and token. Sign-in stays off until both are set.'
			: loginLocked
				? 'Test the connection first.'
				: 'Accounts with access to this Plex server can sign in.'}
		bind:checked={draft.login_enabled}
		disabled={loginLocked}
	/>
{/snippet}

<QueryBoundary query={section} what="the Plex settings">
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			<TextField
				label="Plex URL"
				type="url"
				mono
				placeholder="http://plex:32400"
				bind:value={draft.plex_url}
				error={section.fieldError('plex_url', 'Plex URL')}
			/>
			<SecretField
				label="Plex token"
				mask={SECRET_MASK}
				placeholder="Paste your Plex token"
				help="Or sign in with Plex to fill it in."
				bind:value={draft.plex_token}
				error={section.fieldError('plex_token', 'Plex token')}
			/>
			<div class="flex flex-wrap items-center gap-3">
				{#if oauthPending}
					<span class="loading loading-spinner loading-sm motion-keep" aria-hidden="true"></span>
					<span class="text-sm text-muted" role="status">
						Finish signing in to Plex to continue.
					</span>
					{#if oauthUrl}
						<a
							href={outsideLink(oauthUrl)}
							target="_blank"
							rel="noopener noreferrer"
							class="link link-primary text-sm"
						>
							Open sign-in page
						</a>
					{/if}
					<Button variant="ghost" size="xs" onclick={cancelOAuth}>Cancel</Button>
				{:else}
					<Button variant="outline" size="sm" onclick={startOAuth}>Sign in with Plex</Button>
				{/if}
			</div>
			{#if oauthError}
				<p class="text-sm text-error" role="alert">{oauthError}</p>
			{/if}

			{#if (draft.plex_url && draft.plex_token) || libraries.length > 0 || loadingLibraries}
				<fieldset class="flex flex-col gap-2">
					<legend class="mb-2 flex w-full items-center justify-between text-sm font-semibold">
						Music libraries
						<Button variant="ghost" size="xs" onclick={fetchLibraries} disabled={loadingLibraries}>
							Refresh
						</Button>
					</legend>
					{#if loadingLibraries}
						<div class="flex items-center gap-2 text-sm text-muted" role="status" aria-busy="true">
							<span class="loading loading-spinner loading-sm motion-keep" aria-hidden="true"
							></span>
							<span>Loading libraries...</span>
						</div>
					{:else if librariesError}
						<p class="text-sm text-error" role="alert">{librariesError}</p>
					{:else if libraries.length > 0}
						{#each libraries as lib (lib.key)}
							<label class="flex min-h-11 cursor-pointer items-center gap-3">
								<input
									type="checkbox"
									class="checkbox checkbox-sm"
									checked={draft.music_library_ids?.includes(lib.key) ?? false}
									onchange={() => toggleLibrary(draft, lib.key)}
								/>
								<span class="text-sm">{lib.title}</span>
							</label>
						{/each}
					{:else}
						<p class="text-sm text-muted">Test the connection to list your Plex libraries.</p>
					{/if}
				</fieldset>
			{/if}

			{#if section.bar.joined}
				<SaveBar {...section.bar} testLabel="Test connection" />
				{@render switches(draft)}
			{:else}
				{@render switches(draft)}
				<SaveBar {...section.bar} testLabel="Test connection" />
			{/if}
		</div>
	{/snippet}
</QueryBoundary>
