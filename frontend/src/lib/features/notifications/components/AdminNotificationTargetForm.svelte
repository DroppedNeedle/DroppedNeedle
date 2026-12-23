<!--
	Inline add/edit form for one admin notification target (ntfy, Discord, or
	generic webhook), matching ScrobbleServerForm's inline-save pattern.
-->
<script lang="ts">
	import { untrack } from 'svelte';
	import { ApiError } from '$lib/api/errors';
	import {
		createAdminNotificationTargetMutation,
		createUpdateAdminNotificationTargetMutation,
		type AdminTargetInput,
		type AdminTargetView
	} from '$lib/features/notifications/queries/notifications.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import { guardUnsaved, same } from '$lib/ui/settingsSection.svelte';
	import type { NotificationKind } from './deliveryWords';

	interface Props {
		target?: AdminTargetView | null;
		ntfyServerConfigured: boolean;
		onsaved: (target: AdminTargetView) => void;
		oncancel: () => void;
		onremove?: () => void;
	}

	let { target = null, ntfyServerConfigured, onsaved, oncancel, onremove }: Props = $props();

	const editing = untrack(() => target);
	let name = $state(editing?.name ?? '');
	let kind = $state<NotificationKind>(editing?.kind ?? 'discord');
	let ntfyTopic = $state(editing?.ntfy_topic ?? '');
	let url = $state(editing && editing.kind !== 'ntfy' ? SECRET_MASK : '');
	let secret = $state(editing?.has_secret ? SECRET_MASK : '');
	let allowLan = $state(editing?.allow_lan ?? false);
	let enabled = $state(editing?.enabled ?? true);
	let approvalWaiting = $state(editing?.events.approval_waiting ?? true);
	let importHeld = $state(editing?.events.import_held ?? true);
	let albumUpgraded = $state(editing?.events.album_upgraded ?? false);
	let problem = $state<{ field: string | null; message: string } | null>(null);

	const fields = () => ({
		name,
		kind,
		ntfyTopic,
		url,
		secret,
		allowLan,
		enabled,
		approvalWaiting,
		importHeld,
		albumUpgraded
	});
	const opened = fields();

	export const form = {
		get dirty() {
			return !same(fields(), opened);
		},
		discard: () => oncancel()
	};
	guardUnsaved(form);

	const createMut = createAdminNotificationTargetMutation();
	const updateMut = createUpdateAdminNotificationTargetMutation();
	const saving = $derived(createMut.isPending || updateMut.isPending);

	const FIELDS = ['name', 'kind', 'ntfy_topic', 'url', 'secret'];

	const kindOptions = $derived([
		{
			value: 'ntfy' as const,
			label: ntfyServerConfigured ? 'ntfy topic' : 'ntfy topic (configure ntfy server above)'
		},
		{ value: 'discord' as const, label: 'Discord webhook' },
		{ value: 'webhook' as const, label: 'Generic webhook' }
	]);

	function check(): { field: string; message: string } | null {
		const trimmed = name.trim();
		if (!trimmed || trimmed.length > 48) {
			return { field: 'name', message: 'Enter a name up to 48 characters.' };
		}
		if (kind === 'ntfy' && !ntfyTopic.trim()) {
			return { field: 'ntfy_topic', message: 'Enter an ntfy topic name.' };
		}
		if (kind !== 'ntfy' && !url.trim()) {
			return {
				field: 'url',
				message: kind === 'discord' ? 'Enter a Discord webhook URL.' : 'Enter a webhook URL.'
			};
		}
		return null;
	}

	function refused(error: unknown, fallback: string) {
		if (!(error instanceof ApiError) || error.status >= 500) {
			return { field: null, message: fallback };
		}
		if (error.details && typeof error.details === 'object') {
			const { field } = error.details as Record<string, unknown>;
			if (typeof field === 'string' && FIELDS.includes(field)) {
				return { field, message: error.message };
			}
		}
		return { field: null, message: error.message };
	}

	const fieldError = (field: string) => (problem?.field === field ? problem.message : null);

	async function submit() {
		problem = check();
		if (problem) return;
		const body: AdminTargetInput = {
			name: name.trim(),
			kind,
			ntfy_topic: kind === 'ntfy' ? ntfyTopic.trim() : null,
			url: kind === 'ntfy' ? null : url.trim(),
			secret: kind === 'webhook' ? secret : null,
			allow_lan: kind === 'webhook' ? allowLan : false,
			enabled,
			events: {
				approval_waiting: approvalWaiting,
				import_held: importHeld,
				album_upgraded: albumUpgraded
			}
		};
		try {
			const saved = editing
				? await updateMut.mutateAsync({ id: editing.id, body })
				: await createMut.mutateAsync(body);
			onsaved(saved);
		} catch (error) {
			problem = refused(error, "Couldn't save the target. Try again.");
		}
	}
</script>

<div
	class="dn-notify-form"
	role="group"
	aria-label={editing ? `Edit ${editing.name}` : 'New target'}
>
	<p class="dn-set-kicker">{editing ? 'Edit target' : 'New target'}</p>
	<div class="dn-notify-form__grid">
		<TextField label="Name" bind:value={name} maxlength={48} error={fieldError('name')} />
		<SelectField
			label="Channel"
			bind:value={kind}
			options={kindOptions}
			disabled={Boolean(editing)}
			error={fieldError('kind')}
		/>
	</div>

	{#if kind === 'ntfy'}
		<TextField
			label="ntfy topic"
			mono
			placeholder="droppedneedle-admin"
			help="Published on the ntfy server configured above."
			bind:value={ntfyTopic}
			error={fieldError('ntfy_topic')}
		/>
	{:else if kind === 'discord'}
		<SecretField
			label="Discord webhook URL"
			mask={editing ? SECRET_MASK : undefined}
			placeholder="https://discord.com/api/webhooks/..."
			help={editing && editing.url_display
				? `Saved webhook: ${editing.url_display}`
				: 'Paste a discord.com or discordapp.com webhook URL.'}
			bind:value={url}
			error={fieldError('url')}
		/>
	{:else}
		<SecretField
			label="Webhook URL"
			mask={editing ? SECRET_MASK : undefined}
			placeholder="https://hooks.example.com/droppedneedle"
			help={editing && editing.url_display
				? `Saved address: ${editing.url_display}`
				: 'HTTPS endpoint receiving JSON POST alerts.'}
			bind:value={url}
			error={fieldError('url')}
		/>
		<SecretField
			label="Signing secret (optional)"
			mask={editing?.has_secret ? SECRET_MASK : undefined}
			placeholder="Shared HMAC-SHA256 secret"
			help="Signs payloads with X-DroppedNeedle-Signature: sha256=..."
			bind:value={secret}
			error={fieldError('secret')}
		/>
		<ToggleRow
			label="Allow private / LAN address"
			description="Allow local network addresses and plain http:// for this webhook."
			bind:checked={allowLan}
		/>
	{/if}

	<div class="dn-notify-form__events">
		<p class="dn-set-kicker">Events</p>
		<ToggleRow
			label="Approvals waiting"
			description="When a request, batch, or restricted-library add needs approval."
			bind:checked={approvalWaiting}
		/>
		<ToggleRow
			label="Imports held"
			description="When a download or drop import needs manual review."
			bind:checked={importHeld}
		/>
		<ToggleRow
			label="Albums upgraded"
			description="When an automatic upgrade replaces an album with a better copy."
			bind:checked={albumUpgraded}
		/>
	</div>

	<ToggleRow
		label="Enabled"
		description="Send matching admin alerts to this target."
		bind:checked={enabled}
	/>

	<div class="dn-notify-form__foot">
		{#if problem && !problem.field}
			<p class="text-sm text-error" role="alert">{problem.message}</p>
		{/if}
		<div class="dn-notify-form__acts">
			{#if editing && onremove}
				<Button variant="danger-ghost" size="sm" onclick={onremove}>Remove</Button>
			{/if}
			<Button variant="ghost" size="sm" onclick={oncancel}>Cancel</Button>
			<AsyncButton variant="primary" size="sm" pending={saving} onclick={submit}>
				Save target
			</AsyncButton>
		</div>
	</div>
</div>

<style>
	.dn-notify-form {
		display: grid;
		gap: 0.75rem;
		padding: 1rem;
		border: 1px solid var(--dn-edge);
		border-radius: var(--radius-box, 0.75rem);
		background: var(--color-base-100);
	}
	.dn-notify-form__grid {
		display: grid;
		gap: 0.75rem;
	}
	@media (min-width: 768px) {
		.dn-notify-form__grid {
			grid-template-columns: minmax(0, 1.2fr) minmax(0, 1fr);
		}
	}
	.dn-notify-form__events {
		display: grid;
		gap: 0.625rem;
		padding-top: 0.5rem;
		border-top: 1px solid var(--dn-line);
	}
	.dn-notify-form__foot {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem 0.75rem;
		padding-top: 0.75rem;
		border-top: 1px solid var(--dn-line);
	}
	.dn-notify-form__acts {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
		margin-left: auto;
	}
</style>
