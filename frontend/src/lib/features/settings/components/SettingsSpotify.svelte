<!--
	The shared Spotify app credentials and the redirect address to register
	with Spotify: the Spotify row on Settings > Services. People link their
	own Spotify account on their profile.
-->
<script lang="ts">
	import { profileHref } from '$lib/features/settings/state/settingsPages';
	import { v3 } from '$lib/api/v3/endpoint';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import { getApiUrl } from '$lib/api/api-utils';
	import {
		createSaveSpotifySettingsMutation,
		getSpotifySettingsQuery
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import { getSpotifyRedirectUriQuery } from '$lib/features/playlists/queries/spotify.svelte';
	import { Copy, ExternalLink, TriangleAlert } from 'lucide-svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

	let copied = $state(false);

	function copyRedirectUri() {
		navigator.clipboard
			.writeText(redirectUri)
			.then(() => {
				copied = true;
				setTimeout(() => (copied = false), 2000);
			})
			.catch(() => {
				/* clipboard unavailable (insecure context / permission denied) - ignore */
			});
	}

	const section = createSettingsSection(
		getSpotifySettingsQuery(),
		createSaveSpotifySettingsMutation()
	);

	const redirectQuery = getSpotifyRedirectUriQuery(() => section.saved?.spotify_redirect_origin);
	// When the server cannot say, the callback on this page's own origin is the best guess.
	const redirectUri = $derived(
		redirectQuery.data?.redirect_uri ??
			(redirectQuery.isError
				? new URL(
						getApiUrl(v3('/api/v3/acquire/spotify/auth/callback')),
						window.location.origin
					).toString()
				: '')
	);

	// The server builds the address from the request when no origin is saved,
	// so behind a proxy it does not know about it can name the wrong one.
	const addressIsElsewhere = $derived.by(() => {
		if (!redirectUri || section.saved?.spotify_redirect_origin.trim()) return false;
		try {
			return new URL(redirectUri).origin !== window.location.origin;
		} catch {
			return false;
		}
	});

	const hasCredentials = $derived(
		Boolean(section.draft?.client_id.trim() && section.draft?.client_secret.trim())
	);
	const enableLocked = $derived(!hasCredentials && !section.draft?.enabled);
</script>

<QueryBoundary query={section} what="the Spotify settings">
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			<p class="text-sm text-muted">
				One Spotify app for everyone. Each person links their own account on their
				<a href={profileHref('my-spotify')} class="link link-primary">profile</a> to import playlists.
			</p>
			<Card variant="note" tone="warning" padding="sm">
				<p class="flex items-start gap-2 text-sm">
					<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
					<span>
						A Spotify app in development mode lets in 5 people, each added by email under User
						Management in the
						<a
							href={outsideLink('https://developer.spotify.com/dashboard')}
							target="_blank"
							rel="noopener noreferrer"
							class="link"
						>
							Spotify dashboard
						</a>.
					</span>
				</p>
			</Card>
			<div class="grid gap-4 md:grid-cols-2">
				<TextField
					label="Client ID"
					mono
					placeholder="Spotify Client ID"
					bind:value={draft.client_id}
					error={section.fieldError('client_id', 'Client ID')}
				/>
				<SecretField
					label="Client secret"
					mask={SECRET_MASK}
					placeholder="Spotify Client Secret"
					bind:value={draft.client_secret}
					error={section.fieldError('client_secret', 'Client secret')}
				/>
			</div>
			<TextField
				label="Redirect address (optional)"
				mono
				placeholder="https://music.example.com"
				help="Only needed if the redirect URI below has the wrong address."
				bind:value={draft.spotify_redirect_origin}
				error={section.fieldError('spotify_redirect_origin', 'Redirect address')}
			/>
			<div class="flex flex-col gap-1.5">
				<p class="dn-set-kicker">Redirect URI</p>
				<p class="text-xs text-muted">Add this in your Spotify app's settings.</p>
				<div class="flex items-center gap-2">
					<code class="min-w-0 flex-1 rounded-field bg-base-300 px-2.5 py-1.5 text-xs break-all">
						{redirectUri}
					</code>
					<Button
						variant="ghost"
						size="xs"
						pill
						icon={copied ? undefined : Copy}
						class="shrink-0"
						aria-label="Copy redirect URI"
						onclick={copyRedirectUri}
					>
						{#if copied}Copied{/if}
					</Button>
				</div>
				{#if addressIsElsewhere}
					<p class="text-xs text-warning">
						This is not the address you are on. Put {window.location.origin} in Redirect address and save.
					</p>
				{/if}
			</div>
			<a
				href={outsideLink('https://developer.spotify.com/dashboard')}
				target="_blank"
				rel="noopener noreferrer"
				class="inline-flex w-fit items-center gap-1 text-xs text-muted hover:text-title"
			>
				<ExternalLink class="size-3" aria-hidden="true" /> Create a Spotify app for a Client ID and secret
			</a>
			<ToggleRow
				label="Use Spotify"
				description={enableLocked ? 'Add the Client ID and secret first.' : undefined}
				disabled={enableLocked}
				bind:checked={draft.enabled}
			/>
			<SaveBar {...section.bar} />
		</div>
	{/snippet}
</QueryBoundary>
