<!--
	Keys for dashboards and scripts: the API keys row on Settings > Apps and
	keys. Creating and revoking act at once. A new key shows once, in a dialog
	that stays until Done, as it is stored hashed.
-->
<script lang="ts">
	import { Check, Copy, KeyRound, Plus, TriangleAlert } from 'lucide-svelte';

	import {
		createApiKeyMutation,
		createRevokeApiKeyMutation,
		getApiKeysQuery,
		type ApiKeyExpiry,
		type ApiKeyScope,
		type ApiKeySummary,
		type CreateApiKeyResponse
	} from '$lib/features/settings/queries/apiKeys.svelte';
	import { toastStore } from '$lib/stores/toast';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import Field from '$lib/ui/Field.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import RadioCards from '$lib/ui/RadioCards.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import { formatRelativeTime } from '$lib/utils/formatting';

	const MAX_NAME_LEN = 80;

	const scopeOptions: { value: ApiKeyScope; label: string; description: string }[] = [
		{
			value: 'stats_health',
			label: 'Stats & health',
			description: 'Library totals, queue counts, and system health only.'
		},
		{
			value: 'read_only',
			label: 'Read-only',
			description: 'All GET reads except settings, plugins, and user/auth data.'
		},
		{
			value: 'full_access',
			label: 'Full access',
			description: 'Full admin API access. Cannot manage users, auth, or keys.'
		}
	];

	const expiryOptions: { value: ApiKeyExpiry; label: string }[] = [
		{ value: 'never', label: 'Never' },
		{ value: 'days30', label: '30 days' },
		{ value: 'days90', label: '90 days' },
		{ value: 'year1', label: '1 year' }
	];

	const keysQuery = getApiKeysQuery();
	const createMutation = createApiKeyMutation();
	const revokeMutation = createRevokeApiKeyMutation();

	let showCreate = $state(false);
	let name = $state('');
	let scope = $state<ApiKeyScope>('stats_health');
	let expiry = $state<ApiKeyExpiry>('never');
	let createError = $state<string | null>(null);

	let revealed = $state<CreateApiKeyResponse | null>(null);
	let revealOpen = $state(false);
	let copied = $state(false);

	let revokeTarget = $state<ApiKeySummary | null>(null);
	let revokeOpen = $state(false);

	$effect(() => {
		if (!revealOpen && revealed !== null) {
			clearRevealed();
		}
	});

	$effect(() => {
		if (!revokeOpen) {
			revokeTarget = null;
		}
	});

	const trimmedName = $derived(name.trim());
	const nameError = $derived(
		trimmedName.length > MAX_NAME_LEN ? `Name must be ${MAX_NAME_LEN} characters or fewer.` : null
	);
	const canSubmit = $derived(trimmedName.length > 0 && !nameError && !createMutation.isPending);

	function scopeLabel(value: ApiKeyScope): string {
		if (value === 'stats_health') return 'Stats & health';
		if (value === 'read_only') return 'Read-only';
		return 'Full access';
	}

	function scopeTone(value: ApiKeyScope): 'info' | 'neutral' | 'warning' {
		if (value === 'stats_health') return 'info';
		if (value === 'read_only') return 'neutral';
		return 'warning';
	}

	function formatExpiryDate(unixSecs: number): string {
		return new Date(unixSecs * 1000).toISOString().slice(0, 10);
	}

	function openCreate() {
		createError = null;
		showCreate = true;
	}

	function cancelCreate() {
		showCreate = false;
		name = '';
		scope = 'stats_health';
		expiry = 'never';
		createError = null;
	}

	async function handleCreate(event: SubmitEvent) {
		event.preventDefault();
		if (!canSubmit) return;
		createError = null;
		try {
			const created = await createMutation.mutateAsync({
				name: trimmedName,
				scope,
				expiry
			});
			cancelCreate();
			revealed = created;
			copied = false;
			revealOpen = true;
		} catch (error) {
			createError =
				error instanceof Error && error.message
					? error.message
					: 'Could not create API key. Try again.';
		}
	}

	async function copyToken() {
		if (!revealed) return;
		const writeText = navigator.clipboard?.writeText;
		if (!writeText) {
			toastStore.notify('Clipboard unavailable. Select and copy the key manually.', 'error');
			return;
		}
		try {
			await writeText.call(navigator.clipboard, revealed.token);
			copied = true;
			toastStore.notify('API key copied', 'success');
		} catch (error) {
			toastStore.fromError(error, 'Could not copy key. Select and copy it manually.');
		}
	}

	function closeReveal() {
		revealOpen = false;
		clearRevealed();
	}

	function clearRevealed() {
		revealed = null;
		copied = false;
		createMutation.reset();
	}

	function askRevoke(item: ApiKeySummary) {
		revokeTarget = item;
		revokeOpen = true;
	}

	async function confirmRevoke() {
		if (!revokeTarget) return;
		const target = revokeTarget;
		await revokeMutation.mutateAsync(target.id);
		toastStore.notify(`Revoked "${target.name}"`, 'success');
	}
</script>

<div>
	<div class="flex flex-col gap-4">
		<div class="flex flex-wrap items-center gap-3">
			<p class="min-w-0 flex-1 text-sm text-muted">
				For dashboards and scripts. <code>/health</code> needs no key.
			</p>
			<Button variant="outline" size="sm" icon={Plus} onclick={openCreate} disabled={showCreate}>
				New key
			</Button>
		</div>

		{#if showCreate}
			<section class="rounded-box border border-line bg-base-100 p-4">
				<form class="flex flex-col gap-4" onsubmit={handleCreate}>
					<h4 class="dn-set-kicker">Create API key</h4>

					<TextField
						label="Key name"
						placeholder="Homepage dashboard"
						bind:value={name}
						error={nameError}
						disabled={createMutation.isPending}
						required
					/>

					<Field label="Scope">
						<RadioCards
							label="Scope"
							options={scopeOptions}
							bind:value={scope}
							class="sm:grid-cols-3"
						/>
					</Field>

					<Field label="Expires">
						<div>
							<SegmentedChoice
								label="Expires"
								options={expiryOptions}
								bind:value={expiry}
								disabled={createMutation.isPending}
							/>
						</div>
					</Field>

					{#if createError}
						<div class="alert alert-error text-sm" role="alert">
							<TriangleAlert class="h-4 w-4 shrink-0" aria-hidden="true" />
							<span>{createError}</span>
						</div>
					{/if}

					<div class="flex justify-end gap-2 border-t border-line pt-3">
						<Button variant="ghost" onclick={cancelCreate} disabled={createMutation.isPending}>
							Cancel
						</Button>
						<AsyncButton
							type="submit"
							variant="primary"
							pending={createMutation.isPending}
							disabled={!canSubmit}
						>
							Create key
						</AsyncButton>
					</div>
				</form>
			</section>
		{/if}

		<section class="flex flex-col gap-3 border-t border-line pt-4">
			<div class="flex items-center justify-between gap-2">
				<h4 class="dn-set-kicker">Keys</h4>
				{#if keysQuery.data}
					<StatusChip tone="neutral" size="xs">{keysQuery.data.keys.length}</StatusChip>
				{/if}
			</div>

			<QueryBoundary query={keysQuery} what="API keys" isEmpty={(data) => data.keys.length === 0}>
				{#snippet empty()}
					<div class="py-4">
						<EmptyState
							icon={KeyRound}
							title="No API keys yet"
							description="Create a key for a dashboard or script. /health stays public with no key."
						/>
					</div>
				{/snippet}

				{#snippet children(data)}
					<div class="api-key-list">
						<div class="api-key-head" aria-hidden="true">
							<span>Name</span>
							<span>Scope</span>
							<span>Last used</span>
							<span>Expires</span>
							<span class="text-right">Action</span>
						</div>
						{#each data.keys as item (item.id)}
							<div class="api-key-row">
								<div class="min-w-0">
									<div class="truncate text-sm font-semibold">{item.name}</div>
									<div class="mt-0.5 truncate font-mono text-xs text-muted">
										{item.key_prefix}...<span aria-hidden="true">
											&nbsp;·&nbsp;
										</span>{item.created_by}
									</div>
								</div>
								<div class="api-key-scope">
									<StatusChip tone={scopeTone(item.scope)} size="xs">
										{scopeLabel(item.scope)}
									</StatusChip>
								</div>
								<div class="api-key-used font-mono text-xs tabular-nums text-muted">
									<span class="api-key-mobile-label">Used </span>
									{#if item.last_used_at}
										{formatRelativeTime(new Date(item.last_used_at * 1000))}
									{:else}
										Never
									{/if}
								</div>
								<div class="api-key-exp font-mono text-xs tabular-nums text-muted">
									<span class="api-key-mobile-label">Expires </span>
									{#if item.expired}
										<StatusChip tone="error" size="xs">Expired</StatusChip>
									{:else if item.expires_at}
										{formatExpiryDate(item.expires_at)}
									{:else}
										Never
									{/if}
								</div>
								<div class="api-key-action text-right">
									<Button variant="danger-outline" size="xs" onclick={() => askRevoke(item)}>
										Revoke
									</Button>
								</div>
							</div>
						{/each}
					</div>
				{/snippet}
			</QueryBoundary>
		</section>
	</div>

	<Modal
		bind:open={revealOpen}
		title="API key created"
		description="Shown once. Copy and store it now."
		icon={KeyRound}
		iconTone="action"
		size="lg"
		onclose={clearRevealed}
	>
		{#if revealed}
			<div class="flex flex-col gap-3">
				<div class="flex items-center justify-between gap-2">
					<span class="text-sm font-semibold">{revealed.key.name}</span>
					<StatusChip tone={scopeTone(revealed.key.scope)} size="xs">
						{scopeLabel(revealed.key.scope)}
					</StatusChip>
				</div>

				<div class="api-key-warn text-sm" role="note">
					<TriangleAlert class="h-4 w-4 shrink-0" aria-hidden="true" />
					<span>Copy this key now. It is stored hashed and cannot be shown again.</span>
				</div>

				<div class="flex flex-col gap-2 sm:flex-row sm:items-stretch">
					<code
						class="min-w-0 flex-1 break-all rounded-field border border-line bg-base-100 px-3 py-2 font-mono text-xs"
						data-testid="revealed-api-key"
					>
						{revealed.token}
					</code>
					<Button variant="outline" size="sm" icon={copied ? Check : Copy} onclick={copyToken}>
						{copied ? 'Copied' : 'Copy'}
					</Button>
				</div>

				<pre
					class="overflow-x-auto rounded-field border border-line bg-base-100 px-3 py-2 font-mono text-xs text-muted">curl -H "X-Api-Key: {revealed
						.key.key_prefix}..." /api/v3/library/stats</pre>
			</div>
		{/if}

		{#snippet actions()}
			<Button variant="primary" onclick={closeReveal}>Done</Button>
		{/snippet}
	</Modal>

	<ConfirmDialog
		bind:open={revokeOpen}
		title="Revoke API key"
		message={revokeTarget
			? `Revoke "${revokeTarget.name}"? Anything using this key will stop working immediately.`
			: ''}
		confirmLabel="Revoke"
		tone="danger"
		onconfirm={confirmRevoke}
		onclose={() => (revokeTarget = null)}
	/>
</div>

<style>
	.api-key-list {
		display: flex;
		flex-direction: column;
		container-type: inline-size;
	}

	.api-key-head,
	.api-key-row {
		display: grid;
		grid-template-columns: minmax(10rem, 1.5fr) 8.5rem 6.5rem 6.5rem 5.5rem;
		gap: 0.75rem;
		align-items: center;
		padding: 0.625rem 0;
	}

	.api-key-head {
		padding-top: 0;
		border-bottom: 1px solid var(--color-line);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--color-muted);
	}

	.api-key-row {
		border-bottom: 1px solid var(--color-line);
	}

	.api-key-row:last-child {
		border-bottom: none;
		padding-bottom: 0;
	}

	.api-key-mobile-label {
		display: none;
	}

	.api-key-warn {
		display: flex;
		align-items: flex-start;
		gap: 0.625rem;
		padding: 0.75rem 0.875rem;
		border: 1px solid color-mix(in oklab, var(--color-warning) 65%, transparent);
		border-radius: 0.625rem;
		background-color: color-mix(in oklab, var(--color-warning) 9%, var(--color-base-200));
		color: var(--color-base-content);
	}

	.api-key-warn :global(svg:first-child) {
		margin-top: 0.125rem;
		color: var(--color-warning);
	}

	@container (max-width: 42rem) {
		.api-key-mobile-label {
			display: inline;
			color: var(--color-muted);
		}
		.api-key-head {
			display: none;
		}
		.api-key-row {
			grid-template-columns: 1fr auto;
			column-gap: 0.75rem;
			row-gap: 0.375rem;
		}
		.api-key-scope {
			grid-column: 1 / -1;
		}
		.api-key-used {
			grid-column: 1 / 2;
		}
		.api-key-exp {
			grid-column: 2 / 3;
			justify-self: end;
			display: flex;
			align-items: center;
			gap: 0.25rem;
		}
		.api-key-action {
			grid-column: 2 / 3;
			grid-row: 1 / 2;
		}
	}
</style>
