<!--
	Profile > Scrobbling > Listening history: the copy of the person's
	ListenBrainz history kept here. Closed, one line of where it stands, with a
	chip while it imports or after it failed. Open: import it from
	ListenBrainz or from an export file, and, folded below, forget it, which
	asks first.
-->
<script lang="ts">
	import { Download, Eraser, Upload } from 'lucide-svelte';
	import { ApiError } from '$lib/api/errors';
	import { getIntegrationStatusQuery } from '$lib/features/home/queries/home.svelte';
	import { getConnectionsQuery } from '$lib/features/profile/queries/ConnectionsQuery.svelte';
	import { createForgetDiscoverHistoryMutation } from '$lib/features/profile/queries/discover-history.svelte';
	import {
		createImportListeningHistoryMutation,
		createUploadListeningHistoryMutation,
		getListeningHistoryQuery,
		type ListeningHistory
	} from '$lib/features/profile/queries/listening-history.svelte';
	import SettingsRow from '$lib/features/settings/components/SettingsRow.svelte';
	import SettingsValue from '$lib/features/settings/components/SettingsValue.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
	import { historyLine } from './scrobbleWords';

	const historyQuery = getListeningHistoryQuery();
	const history = $derived(historyQuery.data);
	const connections = getConnectionsQuery();
	const lb = $derived(connections.data?.connections.some((c) => c.service === 'listenbrainz'));
	const integration = getIntegrationStatusQuery();
	const lbOff = $derived(integration.data?.listenbrainz === false);

	const upload = createUploadListeningHistoryMutation();
	const importHistory = createImportListeningHistoryMutation();
	const forget = createForgetDiscoverHistoryMutation();
	let fileInput = $state<HTMLInputElement | null>(null);
	let error = $state<string | null>(null);
	let forgetOpen = $state(false);

	const canImport = (h: ListeningHistory) =>
		Boolean(lb) && !lbOff && (h.state == null || h.state === 'forgotten' || h.state === 'failed');
	const busy = (h: ListeningHistory) =>
		h.state === 'pending' || h.state === 'exporting' || h.state === 'importing';

	const failure = (e: unknown, fallback: string) => (e instanceof ApiError ? e.message : fallback);

	async function startImport() {
		error = null;
		try {
			await importHistory.mutateAsync();
		} catch (e) {
			error = failure(e, "Couldn't start the import.");
		}
	}

	async function sendFile(event: Event) {
		const input = event.currentTarget as HTMLInputElement;
		const file = input.files?.[0];
		// Cleared, so choosing the same file again uploads it again.
		input.value = '';
		if (!file) return;
		error = null;
		try {
			await upload.mutateAsync(file);
		} catch (e) {
			error =
				e instanceof ApiError && e.status === 413
					? 'That file is over 512 MB.'
					: failure(e, 'Could not upload that file.');
		}
	}

	async function forgetHistory() {
		try {
			await forget.mutateAsync();
			error = null;
		} catch (e) {
			if (e instanceof ApiError && e.status === 429) {
				throw new Error('Too many tries just now. Try again in a minute.', { cause: e });
			}
			// Each step can run again, so asking again finishes the rest.
			throw new Error('Not all of it was removed. Forget again to finish.', { cause: e });
		}
	}

	const chip = $derived(
		!history
			? historyQuery.isError
				? ({ label: 'Not loaded', tone: 'error' } as const)
				: null
			: busy(history)
				? ({ label: 'Importing', tone: 'info' } as const)
				: history.state === 'failed'
					? ({ label: 'Failed', tone: 'warning' } as const)
					: null
	);
</script>

<SettingsRow block="listening-history" {chip}>
	{#snippet value()}
		{#if history}
			<SettingsValue text={historyLine(history)} />
		{:else}
			<SettingsValue loading={!historyQuery.isError} failed={historyQuery.isError} />
		{/if}
	{/snippet}
	{#if historyQuery.isError && !history}
		<p class="text-sm text-muted">
			Couldn't check your history.
			<Button variant="ghost" size="xs" onclick={() => void historyQuery.refetch()}>
				Try again
			</Button>
		</p>
	{/if}
	{#if history}
		{#if canImport(history)}
			<p class="text-sm text-muted">
				Asks ListenBrainz for a data export (they will email you), then keeps new listens in sync.
			</p>
		{/if}
		{#if history.state == null || history.state === 'forgotten'}
			<p class="text-sm text-muted">
				Coming from Last.fm?
				<a
					href={outsideLink('https://listenbrainz.org/settings/import/')}
					target="_blank"
					rel="noopener noreferrer"
					class="link"
				>
					Import it into ListenBrainz first
				</a>
			</p>
		{/if}
	{/if}
	<input
		type="file"
		accept=".zip,application/zip"
		class="hidden"
		aria-label="Choose a ListenBrainz export file"
		bind:this={fileInput}
		onchange={sendFile}
	/>
	<div class="flex flex-wrap items-center gap-2">
		{#if history && canImport(history)}
			<Button
				variant="primary"
				size="sm"
				icon={Download}
				loading={importHistory.isPending}
				onclick={startImport}
			>
				{history.state == null ? 'Import from ListenBrainz' : 'Import again'}
			</Button>
		{/if}
		<Button
			variant="outline"
			size="sm"
			icon={Upload}
			loading={upload.isPending}
			onclick={() => fileInput?.click()}
		>
			Add a ListenBrainz export file
		</Button>
	</div>
	{#if error}<p class="text-sm text-error" role="alert">{error}</p>{/if}
	<details class="dn-set-details">
		<summary>Forget my history</summary>
		<div class="flex flex-col items-start gap-3">
			<p class="text-sm text-muted">
				Kept for you: your plays here, a copy of your ListenBrainz history, what you told Discover,
				the picks it showed you and how your plays ended. Backups made earlier still hold what they
				held.
			</p>
			<Button variant="danger-outline" size="sm" icon={Eraser} onclick={() => (forgetOpen = true)}>
				Forget my history
			</Button>
		</div>
	</details>
	<ConfirmDialog
		bind:open={forgetOpen}
		title="Forget your history?"
		message="This removes the picks, the play endings and the copy of your ListenBrainz history. Play counts, your library and what you told Discover stay."
		confirmLabel="Forget"
		tone="danger"
		pending={forget.isPending}
		onconfirm={forgetHistory}
	/>
</SettingsRow>
