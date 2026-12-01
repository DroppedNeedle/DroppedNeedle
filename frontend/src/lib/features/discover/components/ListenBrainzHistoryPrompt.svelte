<!--
	Opt-in callout for Discover and Discover > Your taste when ListenBrainz is
	connected on the user's account, server reads are on, and their history has
	never been imported. Clicking starts the export inline and turns into a
	compact progress strip while pending, exporting or importing.
-->
<script lang="ts">
	import { Download, LoaderCircle } from 'lucide-svelte';
	import { ApiError } from '$lib/api/errors';
	import { getIntegrationStatusQuery } from '$lib/features/home/queries/home.svelte';
	import { getConnectionsQuery } from '$lib/features/profile/queries/ConnectionsQuery.svelte';
	import {
		createImportListeningHistoryMutation,
		getListeningHistoryQuery
	} from '$lib/features/profile/queries/listening-history.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';

	interface Props {
		class?: string;
	}

	let { class: className = '' }: Props = $props();

	const titleId = $props.id();

	const connectionsQuery = getConnectionsQuery();
	const integrationQuery = getIntegrationStatusQuery();

	const lbLinked = $derived(
		connectionsQuery.data?.connections.some((c) => c.service === 'listenbrainz') ?? false
	);
	const ready = $derived(
		connectionsQuery.isSuccess &&
			integrationQuery.isSuccess &&
			lbLinked &&
			integrationQuery.data?.listenbrainz !== false
	);

	const historyQuery = getListeningHistoryQuery(() => ready);
	const importMutation = createImportListeningHistoryMutation();

	const historyState = $derived(
		historyQuery.isSuccess ? (historyQuery.data?.state ?? null) : undefined
	);
	const inFlight = $derived(
		historyState === 'pending' || historyState === 'exporting' || historyState === 'importing'
	);

	const dismissKey = $derived(
		authStore.user?.id ? `dn:lb-history-prompt-dismissed:${authStore.user.id}` : null
	);
	let dismissed = $state(false);
	$effect(() => {
		const key = dismissKey;
		if (!key) {
			dismissed = false;
			return;
		}
		try {
			dismissed = localStorage.getItem(key) === '1';
		} catch {
			dismissed = false;
		}
	});

	let importError = $state<string | null>(null);

	const showProgress = $derived(ready && inFlight);
	const showPrompt = $derived(ready && historyState === null && !dismissed);

	function dismiss() {
		dismissed = true;
		const key = dismissKey;
		if (!key) return;
		try {
			localStorage.setItem(key, '1');
		} catch {
			// Ignore storage failures (private mode / quota); keep dismissed for this session.
		}
	}

	async function startImport() {
		importError = null;
		try {
			await importMutation.mutateAsync();
		} catch (e) {
			importError = e instanceof ApiError ? e.message : "Couldn't start the import.";
		}
	}
</script>

{#if showProgress}
	<div class="dn-lb-progress {className}" role="status">
		<LoaderCircle class="size-4 shrink-0 animate-spin motion-keep text-title" aria-hidden="true" />
		<span>
			Importing your ListenBrainz history · ListenBrainz will email you when the export is ready.
		</span>
	</div>
{:else if showPrompt}
	<section class="dn-lb-prompt {className}" aria-labelledby={titleId}>
		<div class="dn-lb-prompt__copy">
			<p class="dn-lb-prompt__kicker">ListenBrainz connected · history not imported</p>
			<h2 id={titleId} class="dn-lb-prompt__title">Pull in your listening history</h2>
			<p class="dn-lb-prompt__desc">
				Add what you listen to elsewhere for sharper weekly picks and mixes.
			</p>
			<p class="dn-lb-prompt__note">
				Asks ListenBrainz for a data export (they will email you), then keeps new listens in sync.
			</p>
			{#if importError}
				<p class="dn-lb-prompt__error" role="alert">{importError}</p>
			{/if}
		</div>
		<div class="dn-lb-prompt__actions">
			<Button
				variant="primary"
				size="display"
				icon={Download}
				loading={importMutation.isPending}
				onclick={startImport}
			>
				Import listening history
			</Button>
			<Button variant="ghost" size="sm" onclick={dismiss}>Not now</Button>
		</div>
	</section>
{/if}

<style>
	.dn-lb-prompt {
		position: relative;
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.875rem 1.25rem;
		padding: 1.125rem 1.25rem;
		overflow: hidden;
		border: 1px solid color-mix(in oklab, var(--dn-action-edge) 45%, var(--dn-line));
		border-radius: var(--radius-box);
		background:
			radial-gradient(
				ellipse 60% 130% at 96% 10%,
				color-mix(in oklab, var(--dn-action) 16%, transparent),
				transparent 64%
			),
			var(--color-base-200);
	}

	:global([data-theme='light']) .dn-lb-prompt {
		background:
			radial-gradient(
				ellipse 60% 130% at 96% 10%,
				color-mix(in oklab, var(--dn-action) 26%, transparent),
				transparent 64%
			),
			var(--color-base-200);
	}

	.dn-lb-prompt__copy {
		display: flex;
		flex: 1 1 20rem;
		flex-direction: column;
		gap: 0.25rem;
		min-width: 0;
	}

	.dn-lb-prompt__kicker {
		margin: 0;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 700;
		letter-spacing: 0.16em;
		text-transform: uppercase;
		color: var(--dn-title);
	}

	.dn-lb-prompt__title {
		margin: 0;
		font-family: var(--font-display);
		font-size: clamp(1.375rem, 2.2vw, 1.75rem);
		font-weight: 400;
		line-height: 1.05;
		letter-spacing: 0.02em;
		text-transform: uppercase;
		color: var(--color-base-content);
		font-synthesis: none;
	}

	.dn-lb-prompt__desc {
		margin: 0.125rem 0 0;
		font-size: 0.875rem;
		line-height: 1.45;
		color: var(--color-base-content);
	}

	.dn-lb-prompt__note {
		margin: 0;
		font-size: 0.75rem;
		line-height: 1.45;
		color: var(--dn-muted);
	}

	.dn-lb-prompt__error {
		margin: 0.25rem 0 0;
		font-size: 0.75rem;
		color: var(--color-error);
	}

	.dn-lb-prompt__actions {
		display: flex;
		flex: 0 1 auto;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.625rem;
		max-width: 100%;
		min-width: 0;
	}

	.dn-lb-progress {
		display: flex;
		align-items: center;
		gap: 0.625rem;
		padding: 0.75rem 1rem;
		border: 1px solid color-mix(in oklab, var(--dn-action-edge) 35%, var(--dn-line));
		border-radius: var(--radius-box);
		background-color: var(--color-base-200);
		font-size: 0.8125rem;
		line-height: 1.45;
		color: var(--color-base-content);
	}
</style>
