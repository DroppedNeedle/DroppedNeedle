<!--
	Where MusicBrainz data comes from: the MusicBrainz source row on
	Settings > Metadata. A chosen source saves with the page once its Test
	passes (a community server also needs its risk ticked); until then the
	page's Save is held and says why. BrainzMash is switched to with its own
	button, and a pending BrainzMash proposal goes through consent, Test and
	Activate here, each acting at once.
-->
<script lang="ts">
	import { tick } from 'svelte';
	import { invalidateMusicBrainzProviderQueries } from '$lib/queries/QueryClient';
	import {
		createActivateBrainzMashMutation,
		createConsentBrainzMashMutation,
		createSaveMusicBrainzSettingsMutation,
		createStageBrainzMashMutation as stageBrainzMashMutation,
		createTestMusicBrainzConnectionMutation
	} from '$lib/features/settings/queries/musicbrainz/MusicBrainzMutations.svelte';
	import { getMusicBrainzSettingsQuery } from '$lib/features/settings/queries/musicbrainz/MusicBrainzQueries.svelte';
	import type {
		BrainzMashBinding,
		BrainzMashPendingProposal,
		MusicBrainzSettingsResponse,
		MusicBrainzSettingsUpdate,
		MusicBrainzSourceMode
	} from '$lib/features/settings/queries/musicbrainz/types';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import RadioCards from '$lib/ui/RadioCards.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
	import { TriangleAlert } from 'lucide-svelte';

	import {
		BRAINZMASH_ENDPOINT_URL,
		BRAINZMASH_PRIVACY_DISCLOSURE,
		BRAINZMASH_PRIVACY_LINE,
		BRAINZMASH_RATE_MAX,
		COMMUNITY_CONFIRM_LABEL,
		COMMUNITY_RISK_LINE,
		displayVerifyMessage,
		musicBrainzGuideHref,
		MUSICBRAINZ_SOURCE_CARDS,
		OFFICIAL_ENDPOINT_URL,
		sourceBounds
	} from './musicBrainzSourceCopy';

	interface MusicBrainzTestResult {
		valid: boolean;
		message: string;
	}

	interface SourceForm {
		source_mode: MusicBrainzSourceMode;
		api_url: string;
		rate_limit: number;
		community_acknowledged: boolean;
	}

	const settingsQuery = getMusicBrainzSettingsQuery();
	const saveMutation = createSaveMusicBrainzSettingsMutation();
	const consentMutation = createConsentBrainzMashMutation();
	const verifyMutation = createTestMusicBrainzConnectionMutation();
	const stageMutation = stageBrainzMashMutation();
	const activateMutation = createActivateBrainzMashMutation();

	// The server's latest answer: a save or lifecycle action's reply while newer, else the query.
	let settingsOverride = $state.raw<{
		data: MusicBrainzSettingsResponse;
		at: number;
	} | null>(null);
	const settings = $derived(
		settingsOverride && settingsOverride.at >= settingsQuery.dataUpdatedAt
			? settingsOverride.data
			: (settingsQuery.data ?? null)
	);
	let testResult = $state<MusicBrainzTestResult | null>(null);
	let actionError = $state('');
	let actionNotice = $state('');
	let providerSweepPending = $state(false);

	// Why a source cannot be saved or put in use yet, or null.
	function held(form: SourceForm): { field: keyof SourceForm; reason: string } | null {
		if (form.source_mode === 'brainzmash') {
			if (activeMode === 'brainzmash') return null;
			return {
				field: 'source_mode',
				reason: pendingBrainzMash
					? 'Finish the BrainzMash steps in this row.'
					: 'Switch to BrainzMash with its button in this row.'
			};
		}
		if (!form.api_url.trim()) return { field: 'api_url', reason: 'Add the server address.' };
		if (form.source_mode === 'community' && !form.community_acknowledged) {
			return { field: 'community_acknowledged', reason: 'Tick the risk notice first.' };
		}
		if (!switchingAwayFromBrainz && testResult?.valid !== true) {
			return { field: 'source_mode', reason: 'Test the connection first.' };
		}
		return null;
	}

	const section = createSettingsSection<SourceForm>(
		{
			get data() {
				return settings ? toForm(settings) : undefined;
			},
			get isPending() {
				return settingsQuery.isPending;
			},
			get isError() {
				return settingsQuery.isError;
			},
			get error() {
				return settingsQuery.error;
			},
			refetch: () => settingsQuery.refetch()
		},
		{
			mutateAsync: async (form) => {
				actionError = '';
				actionNotice = '';
				const previous = settings;
				const next = await saveMutation.mutateAsync(toUpdate(form));
				await syncResponse(previous, next);
				return toForm(next);
			},
			get isPending() {
				return saveMutation.isPending;
			}
		},
		{
			savedMessage: 'MusicBrainz settings saved.',
			blocked: held
		}
	);

	let selectedMode = $derived(section.draft?.source_mode ?? 'brainzmash');
	let apiUrl = $derived(section.draft?.api_url ?? '');
	let activeMode = $derived(settings?.source_mode ?? 'brainzmash');
	let pendingBrainzMash = $derived(settings?.pending_brainzmash ?? null);
	let activeBrainzMash = $derived(hasValidActiveBrainzMashBinding(settings));
	let switchingAwayFromBrainz = $derived(activeBrainzMash && selectedMode !== 'brainzmash');
	let activeSourceLabel = $derived(
		MUSICBRAINZ_SOURCE_CARDS.find((card) => card.mode === activeMode)?.title ?? activeMode
	);
	let selectedLabel = $derived(
		MUSICBRAINZ_SOURCE_CARDS.find((card) => card.mode === selectedMode)?.title ?? selectedMode
	);
	let selectedBounds = $derived(sourceBounds(selectedMode));
	let isBrainzMash = $derived(selectedMode === 'brainzmash');
	let hasConsent = $derived(pendingBrainzMash?.consented === true);
	let hasVerification = $derived(pendingBrainzMash?.verified === true);
	let actionBusy = $derived(
		saveMutation.isPending ||
			consentMutation.isPending ||
			verifyMutation.isPending ||
			stageMutation.isPending ||
			activateMutation.isPending
	);
	// A source saved earlier as the choice but not yet put in use. Not an
	// edit: the row says so and has its own button to finish it.
	let needsSave = $derived(
		settings !== null &&
			(settings.selected_source_mode ?? settings.source_mode) !== settings.source_mode
	);
	let selectedModeNeedsStage = $derived(
		isBrainzMash && pendingBrainzMash === null && activeMode !== 'brainzmash'
	);
	let displayedTestMessage = $derived(
		testResult ? displayVerifyMessage(testResult.message, selectedMode) : ''
	);

	function hasValidActiveBrainzMashBinding(data: MusicBrainzSettingsResponse | null): boolean {
		if (
			!data ||
			data.source_mode !== 'brainzmash' ||
			typeof data.api_url !== 'string' ||
			data.api_url.trim().replace(/\/+$/, '') !== BRAINZMASH_ENDPOINT_URL ||
			typeof data.source_id !== 'string' ||
			!data.source_id.trim() ||
			!Number.isInteger(data.generation) ||
			data.generation < 1
		) {
			return false;
		}
		// The pinned built-in source is active without an interactive disclosure
		// binding. Binding metadata remains optional audit information.
		return true;
	}

	function toForm(data: MusicBrainzSettingsResponse): SourceForm {
		const mode = data.selected_source_mode ?? data.source_mode;
		const fixedWirePolicy = mode === 'brainzmash' || mode === 'official';
		const customModeFromFixedSource =
			(data.source_mode === 'brainzmash' || data.source_mode === 'official') &&
			(mode === 'mirror' || mode === 'community');
		return {
			source_mode: mode,
			api_url: data.api_url ?? '',
			rate_limit:
				mode === 'brainzmash'
					? BRAINZMASH_RATE_MAX
					: fixedWirePolicy || customModeFromFixedSource
						? 1
						: data.rate_limit,
			community_acknowledged: data.community_acknowledged ?? false
		};
	}

	function toUpdate(form: SourceForm): MusicBrainzSettingsUpdate {
		const mode = form.source_mode;
		const fixedWirePolicy = mode === 'brainzmash' || mode === 'official';
		const rate =
			mode === 'brainzmash' ? BRAINZMASH_RATE_MAX : fixedWirePolicy ? 1 : Number(form.rate_limit);
		return {
			source_mode: mode,
			api_url: mode === 'brainzmash' ? null : form.api_url.trim(),
			rate_limit: Number.isFinite(rate) ? rate : 1,
			community_acknowledged: mode === 'community' ? form.community_acknowledged : null
		};
	}

	function sourceIdentity(data: MusicBrainzSettingsResponse): string {
		return `${data.source_mode}\u0000${data.source_id}\u0000${data.generation}`;
	}

	function bindingFor(proposal: BrainzMashPendingProposal): BrainzMashBinding {
		return {
			access_revision: proposal.access_revision,
			source_id: proposal.source_id,
			generation: proposal.generation,
			disclosure_version: proposal.disclosure_version
		};
	}

	function errorMessage(error: unknown, fallback: string): string {
		return error instanceof Error && error.message.trim() ? error.message : fallback;
	}

	async function sweepProviderCaches(): Promise<void> {
		let succeeded = true;
		try {
			await invalidateMusicBrainzProviderQueries();
		} catch {
			succeeded = false;
		}
		providerSweepPending = !succeeded;
		if (!succeeded) {
			actionError = "Saved, but cached MusicBrainz data wasn't cleared. Save again to retry.";
		}
	}

	async function syncResponse(
		previous: MusicBrainzSettingsResponse | null,
		next: MusicBrainzSettingsResponse
	): Promise<void> {
		const sourceChanged = previous !== null && sourceIdentity(previous) !== sourceIdentity(next);
		settingsOverride = { data: next, at: Date.now() };
		testResult = null;
		if (sourceChanged || providerSweepPending) await sweepProviderCaches();
	}

	// A lifecycle action answers with the new settings; the form follows them.
	async function adoptResponse(
		previous: MusicBrainzSettingsResponse | null,
		next: MusicBrainzSettingsResponse
	): Promise<void> {
		await syncResponse(previous, next);
		await tick();
		section.discard();
	}

	async function stageBrainzMash(): Promise<void> {
		actionError = '';
		actionNotice = '';
		testResult = null;
		const previous = settings;
		try {
			const next = await stageMutation.mutateAsync();
			await adoptResponse(previous, next);
			actionNotice = 'BrainzMash is active. No request was sent to it yet.';
		} catch (error) {
			actionError = errorMessage(error, "Couldn't switch to BrainzMash.");
		}
	}

	async function acceptBrainzMashDisclosure(): Promise<void> {
		const proposal = pendingBrainzMash;
		if (!proposal || proposal.consented) return;
		actionError = '';
		actionNotice = '';
		try {
			const next = await consentMutation.mutateAsync(bindingFor(proposal));
			await adoptResponse(settings, next);
			actionNotice = 'Accepted. You can test BrainzMash now.';
		} catch (error) {
			actionError = errorMessage(error, "Couldn't record your consent.");
		}
	}

	async function testConnection(): Promise<void> {
		const proposal = pendingBrainzMash;
		if (switchingAwayFromBrainz) return;
		if (isBrainzMash && (!proposal || !proposal.consented)) return;
		actionError = '';
		actionNotice = '';
		testResult = null;
		try {
			if (isBrainzMash) {
				const next = await verifyMutation.mutateAsync(
					bindingFor(proposal as BrainzMashPendingProposal)
				);
				await adoptResponse(settings, next);
			} else if (section.draft) {
				await verifyMutation.mutateAsync(toUpdate(section.draft));
			}
			testResult = {
				valid: true,
				message: isBrainzMash ? 'Connected to BrainzMash.' : 'Connected to MusicBrainz.'
			};
			actionNotice = isBrainzMash
				? 'BrainzMash answered. Activate it to finish.'
				: 'MusicBrainz connection verified.';
		} catch (error) {
			testResult = { valid: false, message: errorMessage(error, 'Connection test failed.') };
		}
	}

	async function activateBrainzMashSource(): Promise<void> {
		const proposal = pendingBrainzMash;
		if (!proposal || !proposal.consented || !proposal.verified) return;
		actionError = '';
		actionNotice = '';
		try {
			const next = await activateMutation.mutateAsync(bindingFor(proposal));
			await adoptResponse(settings, next);
			actionNotice = 'BrainzMash is active.';
		} catch (error) {
			actionError = errorMessage(error, "Couldn't activate BrainzMash.");
		}
	}

	async function useChosenSource(): Promise<void> {
		const draft = section.draft;
		if (!draft || section.dirty || held(draft)) return;
		actionError = '';
		actionNotice = '';
		const previous = settings;
		try {
			const next = await saveMutation.mutateAsync(toUpdate(draft));
			await adoptResponse(previous, next);
			actionNotice = `${selectedLabel} is in use.`;
		} catch (error) {
			actionError = errorMessage(error, "Couldn't switch the source.");
		}
	}

	function selectMode(form: SourceForm, mode: MusicBrainzSourceMode): void {
		const previousMode = form.source_mode;
		form.source_mode = mode;
		testResult = null;
		actionError = '';
		actionNotice = '';
		if (mode === 'brainzmash') {
			form.api_url = pendingBrainzMash?.endpoint ?? BRAINZMASH_ENDPOINT_URL;
			form.rate_limit = BRAINZMASH_RATE_MAX;
			return;
		}
		if (mode === 'official') {
			form.api_url = OFFICIAL_ENDPOINT_URL;
			form.rate_limit = 1;
		}
		if (mode === 'mirror' || mode === 'community') {
			const normalizedApiUrl = form.api_url.trim().replace(/\/+$/, '');
			const leavingFixedSource = previousMode === 'brainzmash' || previousMode === 'official';
			const usingBuiltInEndpoint =
				normalizedApiUrl === BRAINZMASH_ENDPOINT_URL || normalizedApiUrl === OFFICIAL_ENDPOINT_URL;
			if (usingBuiltInEndpoint) {
				form.api_url = '';
			}
			if (leavingFixedSource || usingBuiltInEndpoint) {
				form.rate_limit = 1;
			}
		}
	}
</script>

<QueryBoundary query={section} what="the MusicBrainz settings">
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			{#if settings?.clamped_to_official_limits}
				<Card variant="note" tone="warning" padding="sm">
					<p class="flex items-start gap-2 text-sm">
						<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
						<span>Saved at 1 request a second, the most Official allows.</span>
					</p>
				</Card>
			{/if}

			{#if needsSave && !section.dirty && !isBrainzMash}
				<Card variant="note" tone="warning" padding="sm">
					<div class="flex flex-wrap items-center gap-3" data-testid="active-source-preserved">
						<p class="flex min-w-0 flex-1 items-start gap-2 text-sm">
							<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
							<span>
								{selectedLabel} is chosen but not in use yet. {activeSourceLabel} stays in use until you
								switch.
							</span>
						</p>
						<Button
							variant="outline"
							size="sm"
							loading={saveMutation.isPending}
							locked={held(draft)?.reason ?? null}
							onclick={useChosenSource}
						>
							Use {selectedLabel}
						</Button>
					</div>
				</Card>
			{:else if activeMode !== selectedMode}
				<p class="text-sm text-muted" data-testid="active-source-preserved">
					{activeSourceLabel} stays in use until this is saved or activated.
				</p>
			{/if}

			<RadioCards
				label="MusicBrainz data source"
				class="sm:grid-cols-2"
				value={selectedMode}
				onchange={(mode) => selectMode(draft, mode)}
				options={MUSICBRAINZ_SOURCE_CARDS.map((card) => ({
					value: card.mode,
					label: card.title,
					description: card.blurb
				}))}
			/>

			{#if isBrainzMash}
				<p class="font-mono text-sm break-all text-muted">
					{pendingBrainzMash?.endpoint ?? BRAINZMASH_ENDPOINT_URL}
				</p>
				<p class="text-sm text-muted">
					{BRAINZMASH_PRIVACY_LINE} DroppedNeedle sends it at most 10 requests a second.
				</p>

				{#if selectedModeNeedsStage}
					<div>
						<Button
							variant="outline"
							size="sm"
							loading={stageMutation.isPending}
							disabled={actionBusy}
							onclick={stageBrainzMash}
						>
							Switch to BrainzMash
						</Button>
					</div>
				{:else if pendingBrainzMash}
					<div class="flex flex-col gap-3 rounded-box border border-line bg-base-100 p-4">
						<p class="text-sm font-semibold">
							Privacy notice {pendingBrainzMash.disclosure_version}
						</p>
						<p class="text-sm text-muted">{BRAINZMASH_PRIVACY_DISCLOSURE}</p>
						<p class="text-sm text-muted" data-testid="pending-brainzmash-disabled">
							{activeBrainzMash
								? 'BrainzMash stays in use while you review this.'
								: 'Nothing is sent to BrainzMash until you accept, test and activate.'}
						</p>
						<label class="flex cursor-pointer items-start gap-3 text-sm" for="brainzmash-consent">
							<input
								id="brainzmash-consent"
								class="checkbox checkbox-sm mt-0.5 shrink-0"
								type="checkbox"
								checked={hasConsent}
								disabled={hasConsent || actionBusy}
								aria-label="Accept BrainzMash privacy notice"
								onchange={(event) => {
									if ((event.currentTarget as HTMLInputElement).checked)
										void acceptBrainzMashDisclosure();
								}}
							/>
							<span>
								I understand the risks of routing MusicBrainz query data through BrainzMash.
							</span>
						</label>
						<div class="flex flex-wrap gap-2">
							<Button
								variant="outline"
								size="sm"
								loading={verifyMutation.isPending}
								disabled={actionBusy || !hasConsent}
								onclick={testConnection}
							>
								Test connection
							</Button>
							<Button
								variant="outline"
								size="sm"
								loading={activateMutation.isPending}
								disabled={actionBusy || !hasConsent || !hasVerification}
								onclick={activateBrainzMashSource}
							>
								Activate BrainzMash
							</Button>
						</div>
					</div>
				{/if}
			{:else}
				<div class="grid grid-cols-1 gap-x-6 gap-y-4 sm:grid-cols-2">
					{#if selectedMode === 'official'}
						<div>
							<p class="text-sm font-medium">Address</p>
							<p class="mt-1 font-mono text-sm text-muted">{OFFICIAL_ENDPOINT_URL}</p>
						</div>
					{:else}
						<TextField
							label={selectedMode === 'mirror' ? 'Mirror address' : 'Server address'}
							mono
							placeholder={selectedMode === 'mirror'
								? 'http://mirror-host:5000/ws/2'
								: 'https://mb.example.org/ws/2'}
							help="Its MusicBrainz API, ending in /ws/2."
							bind:value={draft.api_url}
							error={section.fieldError('api_url', 'Address')}
						/>
					{/if}
					<NumberField
						label="Requests a second"
						min={selectedBounds.allowUnlimitedRate ? 0 : 0.1}
						max={selectedBounds.rateMax}
						step={0.1}
						help={selectedBounds.allowUnlimitedRate
							? `Up to ${selectedBounds.rateMax}. 0 means no limit: keep it low on servers you don't run.`
							: 'Fixed at 1 for this source.'}
						bind:value={() => draft.rate_limit, (next) => (draft.rate_limit = Number(next))}
						error={section.fieldError('rate_limit', 'Requests a second')}
					/>
				</div>

				{#if selectedMode === 'community'}
					<Card variant="note" tone="warning" padding="sm">
						<p class="flex items-start gap-2 text-sm" role="alert">
							<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
							<span>{COMMUNITY_RISK_LINE}</span>
						</p>
					</Card>
					<label
						class="flex cursor-pointer items-start gap-3 text-sm"
						for="community-acknowledgment"
					>
						<input
							id="community-acknowledgment"
							type="checkbox"
							class="checkbox checkbox-sm mt-0.5 shrink-0"
							checked={draft.community_acknowledged}
							onchange={(event) =>
								(draft.community_acknowledged = (event.currentTarget as HTMLInputElement).checked)}
						/>
						<span>{COMMUNITY_CONFIRM_LABEL}</span>
					</label>
				{/if}

				{#if selectedMode !== 'official'}
					<p class="text-sm text-muted">
						Search and freshness depend on how this server is run.
						<a
							href={outsideLink(musicBrainzGuideHref(selectedMode))}
							target="_blank"
							rel="noopener noreferrer"
							class="link link-primary"
						>
							{selectedMode === 'mirror' ? 'Mirror setup guide' : 'Choosing a server'}
						</a>
					</p>
				{/if}

				<div class="flex flex-wrap items-center gap-3">
					<Button
						variant="outline"
						size="sm"
						loading={verifyMutation.isPending}
						disabled={actionBusy || !apiUrl.trim() || switchingAwayFromBrainz}
						onclick={testConnection}
					>
						Test connection
					</Button>
					<p
						class="min-w-0 flex-1 text-sm"
						class:text-success={testResult?.valid}
						class:text-error={testResult && !testResult.valid}
						class:text-muted={!testResult}
						role="status"
					>
						{#if testResult}
							{displayedTestMessage}
						{:else if switchingAwayFromBrainz}
							Test is off while BrainzMash is in use: no other source is asked before you save.
						{/if}
					</p>
				</div>
				<SaveBar {...section.bar} />
			{/if}

			{#if testResult && isBrainzMash}
				<p
					class="text-sm"
					class:text-success={testResult.valid}
					class:text-error={!testResult.valid}
					role="status"
				>
					{displayedTestMessage}
				</p>
			{/if}
			{#if actionError}
				<p class="text-sm text-error" role="alert">{actionError}</p>
			{/if}
			{#if actionNotice}
				<p class="text-sm text-success" role="status" aria-live="polite">{actionNotice}</p>
			{/if}

			{#if !(activeBrainzMash && isBrainzMash && !pendingBrainzMash)}
				<div>
					<Button variant="ghost" size="sm" onclick={stageBrainzMash} disabled={actionBusy}>
						Reset to BrainzMash
					</Button>
				</div>
			{/if}
		</div>
	{/snippet}
</QueryBoundary>
