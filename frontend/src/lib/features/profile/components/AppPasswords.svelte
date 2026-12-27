<!--
	Profile > Apps and sharing > App-passwords: the person's app-passwords,
	each with its revoke and its confirm, and a new one made by name. A new
	app-password's secret is shown once, in a dialog; closing it forgets it.
-->
<script lang="ts">
	import { ApiError } from '$lib/api/errors';
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { Copy, Plus, Trash2, TriangleAlert } from 'lucide-svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import {
		APP_PASSWORD_CAP,
		createAppPasswordMutation,
		createRevokeAppPasswordMutation,
		getAppPasswordsQuery,
		getConnectAppsSettingsQuery,
		type AppPasswordView
	} from '$lib/features/profile/queries/connect-apps.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import Field from '$lib/ui/Field.svelte';
	import Input from '$lib/ui/Input.svelte';
	import Modal from '$lib/ui/Modal.svelte';

	const settingsQuery = getConnectAppsSettingsQuery();
	const passwordsQuery = getAppPasswordsQuery();
	const create = createAppPasswordMutation();
	const revoke = createRevokeAppPasswordMutation();

	let newName = $state('');
	// The secret dialog is open while this is set; closing it clears the secret.
	let revealedSecret = $state<string | null>(null);
	let revealedName = $state('');
	let pendingRevoke = $state<AppPasswordView | null>(null);

	const bothOff = $derived(
		settingsQuery.data !== undefined &&
			!settingsQuery.data.subsonic_enabled &&
			!settingsQuery.data.jellyfin_enabled
	);
	const cap = APP_PASSWORD_CAP;
	const atCap = $derived((passwordsQuery.data?.length ?? 0) >= cap);

	const SUGGESTED_NAMES = [
		'Symfonium (phone)',
		'Feishin (desktop)',
		'Finamp (tablet)',
		'Jellify (phone)',
		'Manet (iPad)'
	];

	async function handleCreate() {
		const name = newName.trim();
		if (!name) {
			toastStore.show({ message: 'Give the app-password a name first', type: 'error' });
			return;
		}
		try {
			const result = await create.mutateAsync(name);
			revealedSecret = result.secret;
			revealedName = result.name;
			newName = '';
		} catch (err) {
			toastStore.fromError(err, 'Could not create app-password', {
				message:
					err instanceof ApiError && err.status === 409
						? 'Limit reached - revoke one first'
						: undefined
			});
		}
	}

	async function confirmRevoke() {
		const target = pendingRevoke;
		if (!target) return;
		try {
			await revoke.mutateAsync(target.id);
			toastStore.show({ message: `Revoked "${target.name}"`, type: 'success' });
		} catch (err) {
			toastStore.fromError(err, 'Could not revoke app-password');
		}
	}

	async function copy(text: string) {
		try {
			await navigator.clipboard.writeText(text);
			toastStore.show({ message: 'Copied', type: 'success' });
		} catch (err) {
			toastStore.fromError(err, 'Could not copy');
		}
	}

	function formatDate(unixSeconds: number | null | undefined): string {
		if (!unixSeconds) return 'Never';
		return new Date(unixSeconds * 1000).toLocaleDateString();
	}
</script>

<p class="text-sm text-muted">
	An app-password lets one app stream your library while your real password stays private. Use one
	per device, so you can turn one off alone.
</p>

{#if bothOff}
	<div class="alert alert-warning" role="note">
		<TriangleAlert class="h-5 w-5" aria-hidden="true" />
		{#if authStore.isAdmin}
			<p>
				Streaming isn't turned on yet. An app-password made now works once you
				<a href={settingsHref('music-apps')} class="link">turn it on in Settings</a>.
			</p>
		{:else}
			<p>
				Streaming isn't turned on yet. An app-password made now works once an admin turns it on.
			</p>
		{/if}
	</div>
{/if}

{#if passwordsQuery.data && passwordsQuery.data.length > 0}
	<div class="overflow-x-auto max-sm:overflow-visible">
		<table class="ca-table ap-table table table-sm">
			<thead>
				<tr>
					<th>Name</th>
					<th>Created</th>
					<th>Last used</th>
					<th>Last client</th>
					<th class="text-right">Action</th>
				</tr>
			</thead>
			<tbody>
				{#each passwordsQuery.data as pw (pw.id)}
					<tr>
						<td class="ap-name font-semibold">{pw.name}</td>
						<td class="ap-fact dn-stack-fact font-mono text-xs tabular-nums">
							<span class="sm:hidden">Created&nbsp;</span>{formatDate(pw.created_at)}
						</td>
						<td class="ap-fact dn-stack-fact font-mono text-xs tabular-nums">
							<span class="sm:hidden">Last used&nbsp;</span>{formatDate(pw.last_used_at)}
						</td>
						<td class="ap-fact dn-stack-fact text-xs sm:text-sm">
							<span class="sm:hidden">Client&nbsp;</span>{pw.last_client ?? '-'}
						</td>
						<td class="ap-actions text-right max-sm:text-left">
							<Button
								variant="outline"
								size="xs"
								class="max-sm:min-h-11 [@media(pointer:coarse)]:min-h-11"
								icon={Trash2}
								aria-label={`Revoke ${pw.name}`}
								onclick={() => (pendingRevoke = pw)}
							>
								Revoke
							</Button>
						</td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
{/if}

<div class="flex max-w-xl flex-wrap items-end gap-2">
	<div class="min-w-48 flex-1">
		<Field label="New app-password name">
			{#snippet children(control)}
				<Input
					{...control}
					label="New app-password name"
					class="w-full"
					list="profile-app-password-names"
					placeholder="Symfonium (phone)"
					bind:value={newName}
				/>
			{/snippet}
		</Field>
		<datalist id="profile-app-password-names">
			{#each SUGGESTED_NAMES as suggestion (suggestion)}
				<option value={suggestion}></option>
			{/each}
		</datalist>
	</div>
	<Button
		variant="primary"
		size="md"
		icon={Plus}
		loading={create.isPending}
		disabled={atCap}
		title={atCap ? 'Revoke one first' : undefined}
		onclick={handleCreate}
	>
		Create
	</Button>
</div>

<Modal
	bind:open={
		() => revealedSecret !== null,
		(open) => {
			if (!open) revealedSecret = null;
		}
	}
	title="Copy your app-password now"
>
	<p class="pb-2 text-sm text-muted">
		This is the only time "{revealedName}" will be shown. If you lose it, revoke it and create a new
		one.
	</p>
	{#if bothOff}
		<p class="pb-2 text-sm text-warning">
			Streaming isn't turned on yet, but this password will work once it's enabled.
		</p>
	{/if}
	<div class="join w-full">
		<Input
			label="App-password secret"
			mono
			class="join-item flex-1"
			readonly
			value={revealedSecret ?? ''}
		/>
		<Button
			variant="primary"
			icon={Copy}
			class="join-item"
			onclick={() => revealedSecret && copy(revealedSecret)}
		>
			Copy
		</Button>
	</div>
	{#snippet actions()}
		<Button onclick={() => (revealedSecret = null)}>Done</Button>
	{/snippet}
</Modal>

<ConfirmDialog
	bind:open={
		() => pendingRevoke !== null,
		(open) => {
			if (!open) pendingRevoke = null;
		}
	}
	title={`Revoke "${pendingRevoke?.name ?? ''}"?`}
	message="Any app or device using this app-password will be disconnected immediately and will need a new one."
	confirmLabel="Revoke"
	tone="danger"
	pending={revoke.isPending}
	onconfirm={confirmRevoke}
/>

<style>
	/* A phone stacks each app-password: name, facts line, then Revoke. */
	@media (max-width: 639px) {
		.ap-table thead {
			display: none;
		}
		.ap-table,
		.ap-table tbody {
			display: block;
		}
		.ap-table tr {
			display: flex;
			flex-wrap: wrap;
			align-items: baseline;
			column-gap: 0.5rem;
			row-gap: 0.375rem;
			padding: 0.75rem 0;
			border-bottom: 1px solid var(--dn-line);
		}
		.ap-table tr:last-child {
			border-bottom: 0;
		}
		.ap-table td {
			display: block;
			padding: 0;
			border: 0;
		}
		.ap-table .ap-name {
			flex-basis: 100%;
		}
		.ap-table .ap-fact {
			color: var(--dn-muted);
		}
		.ap-table .ap-actions {
			flex-basis: 100%;
			padding-top: 0.25rem;
		}
	}
</style>
