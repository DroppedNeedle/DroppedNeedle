<!--
	Settings > Network as folded rows with one save for the page: the public
	address, the content-security policy and HTTPS only (HSTS). The last two
	are one form over the security record, whose password and download fields
	are on Sign-in and access and go back as last read. Both can lock people
	out, so each warning sits above the control it is about, and the closed
	HSTS row says when it is on and for how long.
-->
<script lang="ts">
	import { RotateCcw, TriangleAlert } from 'lucide-svelte';
	import type { SecuritySettings } from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Field from '$lib/ui/Field.svelte';
	import Input from '$lib/ui/Input.svelte';
	import ListField from '$lib/ui/ListField.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
	import SettingsPageBar from './SettingsPageBar.svelte';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import SettingsPublicAddress from './SettingsPublicAddress.svelte';
	import SettingsRow from './SettingsRow.svelte';
	import SettingsValue from './SettingsValue.svelte';
	import { getPublicAddressQuery } from '$lib/features/settings/queries/PublicAddressQueries.svelte';
	import { createSettingsPage } from './settingsPage.svelte';
	import { createSecurityForm, NETWORK_FIELDS, SECURITY_DEFAULTS } from './splitRecords.svelte';

	type PolicyMode = SecuritySettings['content_security_policy'];

	const page = createSettingsPage('network');
	const security = createSecurityForm(NETWORK_FIELDS);
	const addressQuery = getPublicAddressQuery();

	const MAX_FRAMING_ADDRESSES = 8;
	const POLICY_MODES: { value: PolicyMode; label: string }[] = [
		{ value: 'enforce', label: 'Enforce' },
		{ value: 'report_only', label: 'Report only' },
		{ value: 'off', label: 'Off' }
	];
	const POLICY_MODE_HELP: Record<PolicyMode, string> = {
		enforce: 'The browser refuses anything the policy does not allow.',
		report_only:
			'The browser lists in its console what the policy would refuse, and refuses it only for frames.',
		off: 'No policy is sent: the browser limits nothing and anyone may show DroppedNeedle in a frame.'
	};
	const DAY = 24 * 3600;
	const HSTS_PRESETS = [
		{ label: 'Disabled', value: 0 },
		{ label: '1 month', value: 30 * DAY },
		{ label: '6 months', value: 180 * DAY },
		{ label: '1 year', value: 365 * DAY }
	];

	/** How long a Max-Age is, in words. */
	function lasts(seconds: number): string {
		const preset = HSTS_PRESETS.find((option) => option.value === seconds && seconds > 0);
		if (preset) return preset.label;
		const days = Math.round(seconds / DAY);
		if (days >= 1) return `${days.toLocaleString()} ${days === 1 ? 'day' : 'days'}`;
		return `${seconds.toLocaleString()} seconds`;
	}

	function resetPolicy(draft: SecuritySettings) {
		draft.content_security_policy = SECURITY_DEFAULTS.content_security_policy;
		draft.frame_ancestors = [];
	}

	const saved = $derived(security.saved);
	const addresses = $derived(addressQuery.data?.origins ?? null);
	const NOT_LOADED = { label: 'Not loaded', tone: 'error' } as const;
	const policyLabel = (mode: PolicyMode | undefined) =>
		POLICY_MODES.find((option) => option.value === mode)?.label;
</script>

<div class="flex flex-col gap-4">
	<SettingsPaneHeader page="network" />

	<div class="dn-set-rows">
		<SettingsRow
			block="public-address"
			chip={!addresses && addressQuery.isError ? NOT_LOADED : null}
		>
			{#snippet value()}
				<SettingsValue
					loading={!addresses && !addressQuery.isError}
					failed={!addresses && addressQuery.isError}
					mono={Boolean(addresses?.length)}
					text={addresses?.length ? addresses.join(', ') : 'Worked out by itself'}
				/>
			{/snippet}
			<SettingsPublicAddress />
		</SettingsRow>
		<SettingsRow
			block="content-policy"
			chip={saved?.content_security_policy === 'off'
				? { label: 'Off', tone: 'warning' }
				: !saved && security.isError
					? NOT_LOADED
					: null}
		>
			{#snippet value()}
				<SettingsValue
					loading={!saved && !security.isError}
					failed={!saved && security.isError}
					text={policyLabel(saved?.content_security_policy)}
					quiet={saved
						? saved.frame_ancestors.length > 0
							? `${saved.frame_ancestors.length} ${saved.frame_ancestors.length === 1 ? 'site' : 'sites'} may frame it`
							: 'no framing allowed'
						: undefined}
				/>
			{/snippet}
			<QueryBoundary query={security} what="the content policy">
				{#snippet children(draft)}
					<SelectField
						label="Policy"
						bind:value={draft.content_security_policy}
						options={POLICY_MODES}
						help={POLICY_MODE_HELP[draft.content_security_policy]}
						error={security.fieldError('content_security_policy', 'Policy')}
					/>
					<p class="text-sm text-muted">
						A reverse proxy that rewrites the page can leave it blank while the policy is enforced.
						Then stop the server and run
						<code class="text-xs">droppedneedle-tool content-security-policy report-only</code> on the
						host.
					</p>
					<ListField
						label="Allowed to frame DroppedNeedle"
						itemLabel="Address"
						addLabel="Add an address"
						bind:values={draft.frame_ancestors}
						max={MAX_FRAMING_ADDRESSES}
						mono
						placeholder="https://home.example.com"
						empty="No address listed: nobody may show DroppedNeedle in a frame."
						help="Sites that may embed DroppedNeedle, unless the policy is off. Scheme, host and port, no path. Up to {MAX_FRAMING_ADDRESSES}. A site on another domain shows the sign-in page."
						disabled={security.saving}
						error={security.fieldError('frame_ancestors', 'Allowed to frame DroppedNeedle')}
					/>
					<div>
						<Button
							variant="ghost"
							size="sm"
							icon={RotateCcw}
							onclick={() => resetPolicy(draft)}
							disabled={security.saving}
						>
							Reset to defaults
						</Button>
					</div>
				{/snippet}
			</QueryBoundary>
		</SettingsRow>
		<SettingsRow
			block="hsts"
			chip={saved && saved.hsts_max_age > 0
				? { label: 'On', tone: 'success' }
				: !saved && security.isError
					? NOT_LOADED
					: null}
		>
			{#snippet value()}
				<SettingsValue
					loading={!saved && !security.isError}
					failed={!saved && security.isError}
					text={saved && saved.hsts_max_age > 0 ? `On for ${lasts(saved.hsts_max_age)}` : 'Off'}
					quiet={saved && saved.hsts_max_age > 0
						? [
								saved.hsts_include_subdomains ? 'subdomains too' : 'this hostname',
								saved.hsts_preload ? 'preloaded' : null
							]
								.filter(Boolean)
								.join(', ')
						: undefined}
				/>
			{/snippet}
			<QueryBoundary query={security} what="the HTTPS only setting">
				{#snippet children(draft)}
					<Card variant="note" tone="warning" padding="sm">
						<p class="flex items-start gap-2 text-sm">
							<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
							<span>
								<strong>
									Only turn this on if nothing on this hostname is reached over plain HTTP.
								</strong>
								A browser that has seen it refuses plain HTTP to this hostname, on every port, until Max-Age
								runs out. That covers other services on the same hostname too. It is only sent over HTTPS.
							</span>
						</p>
					</Card>
					<Field
						label="Max-Age (seconds)"
						help="0 is off; at most 63072000 (two years). Start with 1 month and raise it once all is well."
						error={security.fieldError('hsts_max_age', 'Max-Age')}
					>
						{#snippet children(control)}
							<div class="flex flex-wrap items-center gap-2">
								<Input
									{...control}
									label="Max-Age (seconds)"
									type="number"
									min="0"
									max="63072000"
									class="w-40"
									bind:value={draft.hsts_max_age}
								/>
								<div class="flex flex-wrap gap-1.5">
									{#each HSTS_PRESETS as preset (preset.value)}
										<Button
											size="xs"
											variant="outline"
											active={draft.hsts_max_age === preset.value}
											aria-pressed={draft.hsts_max_age === preset.value}
											onclick={() => (draft.hsts_max_age = preset.value)}
										>
											{preset.label}
										</Button>
									{/each}
								</div>
							</div>
						{/snippet}
					</Field>
					{#if draft.hsts_max_age > 0}
						<div class="flex flex-col gap-4 border-t border-line pt-4">
							<ToggleRow
								label="Include subdomains"
								description="Every subdomain too. Only if they all serve HTTPS."
								bind:checked={draft.hsts_include_subdomains}
							/>
							<div>
								<ToggleRow
									label="Preload"
									description="Very hard to undo. Only after registering your domain at hstspreload.org."
									bind:checked={draft.hsts_preload}
								/>
								<a
									href={outsideLink('https://hstspreload.org')}
									target="_blank"
									rel="noopener noreferrer"
									class="link link-primary text-sm"
								>
									hstspreload.org
								</a>
								{#if security.fieldError('hsts_preload', 'Preload')}
									<p class="text-sm text-error" role="alert">
										{security.fieldError('hsts_preload', 'Preload')}
									</p>
								{:else if draft.hsts_preload && !draft.hsts_include_subdomains}
									<p class="text-sm text-error" role="alert">
										Preload requires Include subdomains to also be enabled.
									</p>
								{/if}
							</div>
						</div>
					{:else if security.fieldError('hsts_preload', 'Preload')}
						<p class="text-sm text-error" role="alert">
							{security.fieldError('hsts_preload', 'Preload')}
						</p>
					{/if}
				{/snippet}
			</QueryBoundary>
		</SettingsRow>
	</div>

	<SettingsPageBar {page} />
</div>
