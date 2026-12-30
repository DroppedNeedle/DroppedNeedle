<!--
	Sonos speaker playback settings: Local network (LAN) UPnP discovery,
	access control, Docker/VLAN network overrides, and optional Sonos Cloud.
-->
<script lang="ts">
	import { Check, Copy, ExternalLink, Radar, Speaker, TriangleAlert } from 'lucide-svelte';
	import { ApiError } from '$lib/api/errors';
	import { v3 } from '$lib/api/v3/endpoint';
	import {
		createDiscoverSonosMutation,
		createSaveSonosSettingsMutation,
		getSonosSettingsQuery,
		type SonosDiscoverResponse,
		type SonosSettings
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import { profileHref } from '$lib/features/settings/state/settingsPages';
	import { toastStore } from '$lib/stores/toast';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Card from '$lib/ui/Card.svelte';
	import { docsUrl } from '$lib/ui/docsUrl';
	import IconButton from '$lib/ui/IconButton.svelte';
	import ListField from '$lib/ui/ListField.svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import SelectField from '$lib/ui/SelectField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	const SONOS_DOCS = outsideLink(docsUrl('sonos'));
	const SONOS_CALLBACK_PATH = v3('/api/v3/sonos/oauth/callback');

	const MAX_SEED_IPS = 16;

	let copied = $state<string | null>(null);
	let copiedTimer: ReturnType<typeof setTimeout> | null = null;

	function cloudReady(draft: SonosSettings): boolean {
		return Boolean(
			draft.cloud_enabled &&
			draft.client_id.trim() &&
			draft.client_secret.trim() &&
			draft.speaker_address.trim()
		);
	}

	async function copyAddress(address: string): Promise<void> {
		if (copiedTimer !== null) {
			clearTimeout(copiedTimer);
			copiedTimer = null;
		}
		copied = null;
		const writeText = navigator.clipboard?.writeText;
		if (!writeText) {
			toastStore.notify('Clipboard unavailable. Select and copy the address manually.', 'error');
			return;
		}
		try {
			await writeText.call(navigator.clipboard, address);
			copied = address;
			copiedTimer = setTimeout(() => {
				copied = null;
				copiedTimer = null;
			}, 2000);
		} catch (error) {
			toastStore.fromError(error, 'Could not copy the address. Select and copy it manually.');
		}
	}

	function cloudOrigin(speakerAddress: string): string {
		const trimmed = speakerAddress.trim().replace(/\/+$/, '');
		if (trimmed.length > 0) return trimmed;
		return typeof window === 'undefined' ? '' : window.location.origin;
	}

	const ACCESS_OPTIONS = [
		{ value: 'all' as const, label: 'Everyone on this server' },
		{ value: 'admins' as const, label: 'Admins and curators only' }
	];

	const section = createSettingsSection(
		getSonosSettingsQuery(),
		createSaveSonosSettingsMutation(),
		{
			normalize: (draft: SonosSettings): SonosSettings => ({
				...draft,
				local_seed_ips: draft.local_seed_ips.map((ip) => ip.trim()).filter(Boolean),
				local_server_url: draft.local_server_url.trim(),
				client_id: draft.client_id.trim(),
				speaker_address: draft.speaker_address.trim().replace(/\/+$/, '')
			})
		}
	);

	const discoverMutation = createDiscoverSonosMutation();
	let discovery = $state<SonosDiscoverResponse | null>(null);
	let discoverError = $state<string | null>(null);

	const canFindNow = $derived(Boolean(section.saved?.local_enabled));
	const cloudSaved = $derived(Boolean(section.saved && cloudReady(section.saved)));

	function overridesSummary(draft: SonosSettings): string {
		const parts: string[] = [];
		const seedCount = draft.local_seed_ips.filter((ip) => ip.trim().length > 0).length;
		if (seedCount > 0) {
			parts.push(`${seedCount} ${seedCount === 1 ? 'seed IP' : 'seed IPs'}`);
		}
		if (draft.local_server_url.trim().length > 0) {
			parts.push('custom server address');
		}
		return parts.length > 0
			? `Network overrides (${parts.join(', ')})`
			: 'Network overrides (automatic)';
	}

	async function findSpeakers(): Promise<void> {
		discoverError = null;
		try {
			discovery = await discoverMutation.mutateAsync();
		} catch (error) {
			discoverError =
				error instanceof ApiError
					? error.message
					: 'Could not scan the local network for speakers.';
		}
	}
</script>

<QueryBoundary query={section} what="the Sonos settings">
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			<div class="flex flex-col gap-1">
				<div class="flex flex-wrap items-center justify-between gap-2">
					<p class="dn-set-kicker">Local network (LAN)</p>
					{#if SONOS_DOCS}
						<a
							href={SONOS_DOCS}
							target="_blank"
							rel="noopener noreferrer"
							class="inline-flex items-center gap-1 text-xs text-muted underline hover:text-title"
						>
							Setup guide
							<ExternalLink class="size-3" aria-hidden="true" />
						</a>
					{/if}
				</div>
				<p class="text-sm text-muted">
					Play local library tracks directly to Sonos S1 and S2 speakers on the same network over
					UPnP (port 1400). Works without a Sonos developer account.
				</p>
			</div>

			<ToggleRow
				label="Local network speakers"
				description="Show discovered Sonos rooms in the player bar and let speakers stream audio over your LAN."
				bind:checked={draft.local_enabled}
			/>

			<SelectField
				label="Who can control local speakers"
				value={draft.local_admin_only ? 'admins' : 'all'}
				options={ACCESS_OPTIONS}
				help="Track permissions still apply per account regardless of this setting."
				disabled={!draft.local_enabled}
				onchange={(next) => {
					draft.local_admin_only = next === 'admins';
				}}
			/>

			<div class="flex flex-col gap-2.5">
				<div class="flex flex-wrap items-center gap-3">
					<AsyncButton
						variant="neutral"
						size="sm"
						icon={Radar}
						pending={discoverMutation.isPending}
						pendingLabel="Scanning LAN..."
						disabled={!canFindNow}
						onclick={findSpeakers}
					>
						Find speakers
					</AsyncButton>
					{#if !canFindNow}
						<span class="text-xs text-muted">
							{draft.local_enabled
								? 'Save changes first, then scan for speakers.'
								: 'Turn on local network speakers and save to scan.'}
						</span>
					{/if}
				</div>

				{#if discoverError}
					<div role="alert" class="alert alert-error text-sm">
						<TriangleAlert class="size-4 shrink-0" aria-hidden="true" />
						<span>{discoverError}</span>
					</div>
				{/if}

				{#if discovery?.address_warning}
					<Card variant="note" tone="warning" padding="sm">
						<p class="flex items-start gap-2 text-sm">
							<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
							<span>{discovery.address_warning}</span>
						</p>
					</Card>
				{/if}

				{#if discovery}
					{#if discovery.rooms.length === 0}
						<p class="rounded-field border border-line bg-base-100 px-3 py-2.5 text-sm text-muted">
							No Sonos speakers answered on the local network. If DroppedNeedle runs in Docker
							bridge mode or on another VLAN, add one speaker IP under Network overrides below.
						</p>
					{:else}
						<ul
							class="divide-y divide-line rounded-field border border-line bg-base-100"
							aria-label="Discovered Sonos rooms"
						>
							{#each discovery.rooms as room (room.id)}
								<li class="flex flex-col gap-1 px-3 py-2.5">
									<div class="flex flex-wrap items-center justify-between gap-2">
										<div class="flex min-w-0 items-center gap-2">
											<Speaker class="size-4 shrink-0 text-muted" aria-hidden="true" />
											<span class="truncate text-sm font-medium">{room.name}</span>
											{#if room.generation}
												<StatusChip
													size="xs"
													tone={room.generation === 'S2' ? 'success' : 'neutral'}
												>
													{room.generation}
												</StatusChip>
											{/if}
										</div>
										<div class="flex items-center gap-2 font-mono text-xs text-muted tabular-nums">
											{#if room.coordinator_ip}
												<span>{room.coordinator_ip}</span>
											{/if}
											<span>{room.max_bit_depth}-bit max</span>
										</div>
									</div>
									{#if room.members.length > 1}
										<p class="pl-6 font-mono text-[0.6875rem] text-muted">
											Group members:
											{room.members
												.map((m) => (m.is_coordinator ? `${m.name} (lead)` : m.name))
												.join(', ')}
										</p>
									{/if}
								</li>
							{/each}
						</ul>
					{/if}
				{/if}
			</div>

			<details class="rounded-field border border-line bg-base-100 px-3.5 py-2.5">
				<summary class="cursor-pointer py-1 text-sm font-medium select-none">
					{overridesSummary(draft)}
				</summary>
				<div class="mt-3 flex flex-col gap-4 border-t border-line pt-3">
					<ListField
						label="Speaker IP addresses"
						itemLabel="Speaker IP"
						addLabel="Add speaker IP"
						bind:values={draft.local_seed_ips}
						max={MAX_SEED_IPS}
						mono
						placeholder="192.168.1.42"
						empty="Automatic UDP discovery (SSDP) only."
						help="Optional private LAN IP addresses for Docker bridge or routed VLAN setups where SSDP cannot reach speakers. One IP is enough to read the full Sonos topology. Up to {MAX_SEED_IPS}."
						disabled={section.saving}
						error={section.fieldError('local_seed_ips', 'Speaker IP addresses')}
					/>
					<TextField
						label="Local server address"
						mono
						placeholder="http://192.168.1.10:8688"
						help="Optional LAN URL Sonos speakers use to fetch audio when this server is accessed through a reverse proxy or localhost."
						bind:value={draft.local_server_url}
						disabled={section.saving}
						error={section.fieldError('local_server_url', 'Local server address')}
					/>
				</div>
			</details>

			<div class="flex flex-col gap-3 border-t border-line pt-4">
				<div class="flex flex-col gap-1">
					<p class="dn-set-kicker">Sonos Cloud (Optional)</p>
					<p class="text-sm text-muted">
						For remote servers that cannot reach your speakers on a local network. Each listener
						links their own Sonos account under
						{#if cloudSaved}
							<a href={profileHref('my-sonos')} class="link link-primary">
								Profile &gt; Linked accounts &gt; Sonos
							</a>.
						{:else}
							Profile &gt; Linked accounts.
						{/if}
					</p>
				</div>

				<ToggleRow
					label="Enable Sonos Cloud"
					description="Use Sonos Cloud Control when speakers are not on this server's local network."
					bind:checked={draft.cloud_enabled}
				/>

				{#if draft.cloud_enabled}
					<Card variant="note" tone="warning" padding="sm">
						<p class="flex items-start gap-2 text-sm">
							<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
							<span>
								Requires public HTTPS (TLS 1.2) and proxy pass-through for <code>/sonos/</code>.
								Sonos speakers fetch audio directly from your speaker address without your proxy's
								login gate.
							</span>
						</p>
					</Card>

					<div class="grid gap-4 md:grid-cols-2">
						<TextField
							label="Client key"
							mono
							bind:value={draft.client_id}
							disabled={section.saving}
							error={section.fieldError('client_id', 'Client key')}
						/>
						<SecretField
							label="Client secret"
							mask={SECRET_MASK}
							bind:value={draft.client_secret}
							disabled={section.saving}
							error={section.fieldError('client_secret', 'Client secret')}
						/>
					</div>

					<TextField
						label="Speaker address"
						mono
						placeholder="https://music.example.com"
						help="Public HTTPS origin Sonos speakers fetch audio from. No path or query."
						bind:value={draft.speaker_address}
						disabled={section.saving}
						error={section.fieldError('speaker_address', 'Speaker address')}
					/>

					{@const origin = cloudOrigin(draft.speaker_address)}
					{@const redirectUri = `${origin}${withBasePath(SONOS_CALLBACK_PATH)}`}
					{@const eventsUrl = `${origin}${withBasePath('/sonos/events')}`}

					{#snippet address(label: string, value: string)}
						<div class="flex flex-col gap-1.5">
							<p class="dn-set-kicker">{label}</p>
							<div class="flex items-center gap-2">
								<code
									class="min-w-0 flex-1 rounded-field bg-base-300 px-2.5 py-1.5 text-xs break-all"
								>
									{value}
								</code>
								<IconButton
									variant="ghost"
									size="sm"
									shape="square"
									icon={copied === value ? Check : Copy}
									label={copied === value ? 'Copied' : `Copy ${label.toLowerCase()}`}
									class="min-h-11 min-w-11 shrink-0"
									onclick={() => void copyAddress(value)}
								/>
							</div>
						</div>
					{/snippet}

					{@render address('Redirect URI', redirectUri)}
					{@render address('Event callback URL', eventsUrl)}
					<p class="text-xs text-muted">
						Add both addresses to the Sonos developer integration for this client key.
					</p>

					<div class="flex flex-wrap items-center gap-3 text-xs text-muted">
						{#if cloudSaved}
							<a href={profileHref('my-sonos')} class="link link-primary">
								Link your Sonos account in Profile
							</a>
						{:else}
							<span>Save your Cloud settings to link your Sonos account in Profile.</span>
						{/if}
						{#if SONOS_DOCS}
							<a
								href={SONOS_DOCS}
								target="_blank"
								rel="noopener noreferrer"
								class="inline-flex items-center gap-1 underline hover:text-title"
							>
								Sonos Cloud setup guide
								<ExternalLink class="size-3" aria-hidden="true" />
							</a>
						{/if}
					</div>
				{/if}
			</div>

			<SaveBar {...section.bar} />
		</div>
	{/snippet}
</QueryBoundary>
