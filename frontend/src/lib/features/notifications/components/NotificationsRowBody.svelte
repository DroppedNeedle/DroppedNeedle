<!--
	Expanded body of Profile > Linked accounts > Notifications. Mounted inside
	the `my-notifications` SettingsRow so guardUnsaved associates typed
	drafts with the row (showing the Unsaved chip when folded and protecting
	against accidental navigation).
-->
<script lang="ts">
	import { RotateCcw, Send } from 'lucide-svelte';
	import DiscordIcon from '$lib/media/icons/DiscordIcon.svelte';
	import NtfyIcon from '$lib/media/icons/NtfyIcon.svelte';
	import { ApiError } from '$lib/api/errors';
	import {
		createPatchMyNotificationEventsMutation,
		createPutMyNotificationTargetMutation,
		createReEnableMyNotificationTargetMutation,
		createTestMyNotificationsMutation,
		type UserEventsView,
		type UserNotificationsView,
		type UserTargetKind,
		type UserTargetView,
		type UserTestResponse
	} from '$lib/features/notifications/queries/notifications.svelte';
	import { toastStore } from '$lib/stores/toast';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { guardUnsaved } from '$lib/ui/settingsSection.svelte';
	import { describeDeliveryError, formatLastSent, targetStatusChip } from './deliveryWords';

	interface Props {
		data: UserNotificationsView;
	}

	let { data }: Props = $props();

	const putTarget = createPutMyNotificationTargetMutation();
	const patchEvents = createPatchMyNotificationEventsMutation();
	const reEnable = createReEnableMyNotificationTargetMutation();
	const runTestMut = createTestMyNotificationsMutation();

	let ntfyDraft = $state('');
	let ntfyDirty = $state(false);
	let ntfyError = $state<string | null>(null);

	let discordDraft = $state('');
	let discordDirty = $state(false);
	let discordError = $state<string | null>(null);

	let savingKind = $state<UserTargetKind | null>(null);
	let reEnabling = $state<UserTargetKind | null>(null);
	let shownEvents = $state<Partial<Record<keyof UserEventsView, boolean>>>({});
	let testResult = $state<UserTestResponse | null>(null);
	let testError = $state<string | null>(null);

	const ntfyValue = $derived(ntfyDirty ? ntfyDraft : (data.ntfy.ntfy_topic ?? ''));
	const discordValue = $derived(discordDirty ? discordDraft : '');
	const anyUnsaved = $derived(ntfyDirty || discordDirty);

	function discard() {
		ntfyDraft = '';
		ntfyDirty = false;
		ntfyError = null;
		discordDraft = '';
		discordDirty = false;
		discordError = null;
	}

	guardUnsaved({
		get dirty() {
			return anyUnsaved;
		},
		discard
	});

	const EVENT_ITEMS: { key: keyof UserEventsView; label: string; description: string }[] = [
		{
			key: 'request_ready',
			label: 'Request ready',
			description: 'When your requested album or track is in your library.'
		},
		{
			key: 'request_failed',
			label: 'Request failed',
			description: 'When a download fails with no automatic retries left.'
		},
		{
			key: 'request_decided',
			label: 'Request approved or declined',
			description: 'When an admin approves or declines your request.'
		},
		{
			key: 'wanted_arrived',
			label: 'Wanted album arrived',
			description: 'When a wanted album is found and added to your library.'
		},
		{
			key: 'follow_release_queued',
			label: 'Followed artist release queued',
			description: 'When a new release from an artist you follow is queued.'
		},
		{
			key: 'follow_release_out',
			label: 'Followed artist released something',
			description:
				'On release day, once for each new release from an artist you follow, downloading or not.'
		}
	];

	function fieldMessage(error: unknown, fallback: string): string {
		if (error instanceof ApiError && error.status < 500) return error.message;
		return fallback;
	}

	async function saveNtfy(clear = false) {
		ntfyError = null;
		const topic = clear ? '' : ntfyValue.trim();
		if (!clear && !topic) {
			ntfyError = 'Enter an ntfy topic name.';
			return;
		}
		savingKind = 'ntfy';
		try {
			await putTarget.mutateAsync({ kind: 'ntfy', body: { ntfy_topic: topic } });
			ntfyDirty = false;
			ntfyDraft = topic;
			toastStore.show({
				message: clear ? 'ntfy topic removed' : 'ntfy topic saved',
				type: 'success'
			});
		} catch (error) {
			ntfyError = fieldMessage(error, "Couldn't save your ntfy topic.");
		} finally {
			savingKind = null;
		}
	}

	async function saveDiscord(clear = false) {
		discordError = null;
		const webhook = clear ? '' : discordValue.trim();
		if (!clear && !webhook) {
			discordError = 'Paste a Discord webhook URL.';
			return;
		}
		savingKind = 'discord';
		try {
			await putTarget.mutateAsync({ kind: 'discord', body: { discord_webhook: webhook } });
			discordDirty = false;
			discordDraft = '';
			toastStore.show({
				message: clear ? 'Discord webhook removed' : 'Discord webhook saved',
				type: 'success'
			});
		} catch (error) {
			discordError = fieldMessage(error, "Couldn't save your Discord webhook.");
		} finally {
			savingKind = null;
		}
	}

	async function handleReEnable(kind: UserTargetKind) {
		reEnabling = kind;
		try {
			await reEnable.mutateAsync(kind);
			toastStore.show({
				message: `${kind === 'ntfy' ? 'ntfy' : 'Discord'} re-enabled`,
				type: 'success'
			});
		} catch (error) {
			toastStore.fromError(error, "Couldn't re-enable this destination.");
		} finally {
			reEnabling = null;
		}
	}

	async function handleToggleEvent(key: keyof UserEventsView, next: boolean) {
		shownEvents = { ...shownEvents, [key]: next };
		try {
			await patchEvents.mutateAsync({ ...data.events, [key]: next });
		} catch (error) {
			toastStore.fromError(error, "Couldn't update event preference.");
		} finally {
			const { [key]: _removed, ...rest } = shownEvents;
			shownEvents = rest;
		}
	}

	async function sendTest() {
		testError = null;
		testResult = null;
		try {
			testResult = await runTestMut.mutateAsync();
		} catch (error) {
			testError =
				error instanceof ApiError && error.status === 429
					? 'Wait a few seconds before sending another test.'
					: fieldMessage(error, "Couldn't send a test notification.");
		}
	}

	const testDisabledReason = $derived.by(() => {
		if (!data.available) return 'Notifications are turned off in Settings.';
		if (!data.has_targets) return 'Add an ntfy topic or Discord webhook above first.';
		if (anyUnsaved) return 'Save your destination edits before testing.';
		return null;
	});
</script>

{#snippet healthLine(target: UserTargetView, kind: UserTargetKind, allowReEnable: boolean)}
	{#if target.configured}
		{@const chip = targetStatusChip(target)}
		{@const errLine = describeDeliveryError(target.last_error_code)}
		<div class="flex flex-wrap items-center gap-2">
			<StatusChip size="xs" tone={chip.tone}>{chip.label}</StatusChip>
			{#if target.url_display}
				<span class="font-mono text-xs text-muted">{target.url_display}</span>
			{/if}
			<span class="font-mono text-xs tabular-nums text-muted">
				Last sent {formatLastSent(target.last_sent_at)}
			</span>
			{#if !target.enabled && allowReEnable}
				<AsyncButton
					variant="outline"
					size="sm"
					icon={RotateCcw}
					pending={reEnabling === kind}
					onclick={() => handleReEnable(kind)}
				>
					Re-enable
				</AsyncButton>
			{/if}
		</div>
		{#if errLine}
			<p class="text-xs text-warning">{errLine}</p>
		{/if}
	{/if}
{/snippet}

<div class="dn-my-notify">
	{#if !data.available}
		<Card variant="flat" padding="sm">
			<p class="text-sm text-muted">
				Notifications are turned off in Settings. You can still configure your destinations now;
				alerts start once an admin turns notifications on.
			</p>
		</Card>
	{/if}

	<div class="dn-my-notify__section">
		<div class="flex flex-wrap items-baseline justify-between gap-2">
			<p class="dn-set-kicker inline-flex items-center gap-1.5">
				<NtfyIcon class="size-3.5 shrink-0" />
				ntfy
			</p>
			{#if data.ntfy_server_host}
				<span class="font-mono text-xs text-muted">{data.ntfy_server_host}</span>
			{/if}
		</div>
		{#if !data.ntfy_server_configured}
			<p class="text-sm text-muted">
				No ntfy server is configured yet. Ask an admin to add one in Settings.
			</p>
			{#if data.ntfy.configured}
				{@render healthLine(data.ntfy, 'ntfy', false)}
				<div class="flex flex-wrap items-center justify-between gap-2">
					{#if data.ntfy.ntfy_topic}
						<span class="font-mono text-xs text-muted">Saved topic: {data.ntfy.ntfy_topic}</span>
					{/if}
					<Button
						variant="ghost"
						size="sm"
						disabled={savingKind === 'ntfy'}
						onclick={() => saveNtfy(true)}
					>
						Remove
					</Button>
				</div>
				{#if ntfyError}
					<p class="text-xs text-error" role="alert">{ntfyError}</p>
				{/if}
			{/if}
		{:else}
			{@render healthLine(data.ntfy, 'ntfy', true)}
			<div class="dn-my-notify__input-row">
				<div class="dn-my-notify__field">
					<TextField
						label="ntfy topic"
						mono
						placeholder="my-droppedneedle-alerts"
						bind:value={
							() => ntfyValue,
							(next: string) => {
								ntfyDraft = next;
								ntfyDirty = true;
								ntfyError = null;
							}
						}
						error={ntfyError}
					/>
				</div>
				<div class="dn-my-notify__btns">
					<AsyncButton
						variant="outline"
						size="sm"
						pending={savingKind === 'ntfy'}
						disabled={!ntfyValue.trim() || (!ntfyDirty && data.ntfy.configured)}
						onclick={() => saveNtfy(false)}
					>
						Save
					</AsyncButton>
					{#if data.ntfy.configured}
						<Button
							variant="ghost"
							size="sm"
							disabled={savingKind === 'ntfy'}
							onclick={() => saveNtfy(true)}
						>
							Remove
						</Button>
					{/if}
				</div>
			</div>
		{/if}
	</div>

	<div class="dn-my-notify__section">
		<p class="dn-set-kicker inline-flex items-center gap-1.5">
			<DiscordIcon class="size-3.5 shrink-0" />
			Discord
		</p>
		{@render healthLine(data.discord, 'discord', true)}
		<div class="dn-my-notify__input-row">
			<div class="dn-my-notify__field">
				<SecretField
					label="Discord webhook URL"
					placeholder={data.discord.configured
						? 'Paste a new webhook URL to replace the saved one'
						: 'https://discord.com/api/webhooks/...'}
					bind:value={
						() => discordValue,
						(next: string) => {
							discordDraft = next;
							discordDirty = true;
							discordError = null;
						}
					}
					error={discordError}
				/>
			</div>
			<div class="dn-my-notify__btns">
				<AsyncButton
					variant="outline"
					size="sm"
					pending={savingKind === 'discord'}
					disabled={!discordValue.trim()}
					onclick={() => saveDiscord(false)}
				>
					Save
				</AsyncButton>
				{#if data.discord.configured}
					<Button
						variant="ghost"
						size="sm"
						disabled={savingKind === 'discord'}
						onclick={() => saveDiscord(true)}
					>
						Remove
					</Button>
				{/if}
			</div>
		</div>
	</div>

	<div class="dn-my-notify__section">
		<div class="flex flex-wrap items-center gap-3">
			<AsyncButton
				variant="outline"
				size="sm"
				icon={Send}
				pending={runTestMut.isPending}
				disabled={testDisabledReason !== null}
				onclick={sendTest}
			>
				Send test
			</AsyncButton>
			{#if testDisabledReason}
				<span class="text-sm text-muted">{testDisabledReason}</span>
			{/if}
		</div>
		{#if testError}
			<p class="text-sm text-error" role="alert">{testError}</p>
		{/if}
		{#if testResult}
			<div class="flex flex-col gap-1" role="status">
				{#if testResult.ntfy}
					<p class="text-sm {testResult.ntfy.ok ? 'text-success' : 'text-error'}">
						ntfy: {testResult.ntfy.message}
					</p>
				{/if}
				{#if testResult.discord}
					<p class="text-sm {testResult.discord.ok ? 'text-success' : 'text-error'}">
						Discord: {testResult.discord.message}
					</p>
				{/if}
			</div>
		{/if}
	</div>

	<div class="dn-my-notify__section">
		<p class="dn-set-kicker">Events</p>
		{#if !data.has_targets}
			<p class="text-sm text-muted">Add ntfy or Discord above first.</p>
		{:else}
			{#each EVENT_ITEMS as item (item.key)}
				<ToggleRow
					label={item.label}
					description={item.description}
					disabled={patchEvents.isPending}
					bind:checked={
						() => shownEvents[item.key] ?? data.events[item.key],
						(next: boolean) => handleToggleEvent(item.key, next)
					}
				/>
			{/each}
		{/if}
	</div>
</div>

<style>
	.dn-my-notify {
		display: grid;
		gap: 1rem;
	}
	.dn-my-notify__section {
		display: grid;
		gap: 0.625rem;
	}
	.dn-my-notify__section + .dn-my-notify__section {
		padding-top: 0.875rem;
		border-top: 1px solid var(--dn-line);
	}
	.dn-my-notify__input-row {
		display: flex;
		flex-wrap: wrap;
		align-items: flex-end;
		gap: 0.5rem;
	}
	.dn-my-notify__field {
		flex: 1 1 14rem;
		min-width: min(14rem, 100%);
	}
	.dn-my-notify__btns {
		display: flex;
		align-items: center;
		gap: 0.375rem;
		padding-bottom: 0.125rem;
	}
</style>
