<!--
	Settings > Services > Admin notifications: inline-saved CRUD table of up to
	10 admin notification targets (ntfy, Discord, or generic webhook), mirroring
	ScrobbleServersCard with desktop table + mobile stacked rows.
-->
<script lang="ts">
	import { Pencil, Plus, Send, Webhook } from 'lucide-svelte';
	import { MediaQuery } from 'svelte/reactivity';
	import { ApiError } from '$lib/api/errors';
	import DiscordIcon from '$lib/media/icons/DiscordIcon.svelte';
	import NtfyIcon from '$lib/media/icons/NtfyIcon.svelte';
	import {
		createDeleteAdminNotificationTargetMutation,
		createTestAdminNotificationTargetMutation,
		getAdminNotificationTargetsQuery,
		getNotificationSettingsQuery,
		type AdminTargetView
	} from '$lib/features/notifications/queries/notifications.svelte';
	import { toastStore } from '$lib/stores/toast';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button, { type KitIcon } from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { confirmDiscard } from '$lib/ui/settingsSection.svelte';
	import AdminNotificationTargetForm from './AdminNotificationTargetForm.svelte';
	import {
		describeDeliveryError,
		formatLastSent,
		kindLabel,
		targetStatusChip
	} from './deliveryWords';

	const NEW = '__new__';
	const targetsQuery = getAdminNotificationTargetsQuery();
	const settingsQuery = getNotificationSettingsQuery();
	const removeMut = createDeleteAdminNotificationTargetMutation();
	const testMut = createTestAdminNotificationTargetMutation();
	const phone = new MediaQuery('max-width: 767px');

	let open = $state<string | null>(null);
	let openForm = $state<AdminNotificationTargetForm>();
	let removing = $state<AdminTargetView | null>(null);
	let testingId = $state<string | null>(null);
	let testNote = $state<{ name: string; ok: boolean; message: string } | null>(null);

	const ntfyServerConfigured = $derived(Boolean(settingsQuery.data?.ntfy_server?.trim()));

	function openTarget(next: string) {
		if (openForm) confirmDiscard([openForm.form], () => (open = next));
		else open = next;
	}

	function saved(target: AdminTargetView) {
		open = null;
		toastStore.show({ message: `${target.name} saved`, type: 'success' });
	}

	async function runTest(target: AdminTargetView) {
		testingId = target.id;
		testNote = null;
		try {
			const res = await testMut.mutateAsync(target.id);
			testNote = { name: target.name, ok: res.ok, message: res.message };
		} catch (error) {
			const message =
				error instanceof ApiError && error.status === 429
					? 'Wait a few seconds before sending another test.'
					: "Couldn't send test notification.";
			testNote = { name: target.name, ok: false, message };
		} finally {
			testingId = null;
		}
	}

	async function confirmRemove() {
		const target = removing;
		if (!target) return;
		await removeMut.mutateAsync(target.id);
		open = null;
		removing = null;
		toastStore.show({ message: `${target.name} removed`, type: 'success' });
	}

	function kindIcon(kind: AdminTargetView['kind']): KitIcon {
		if (kind === 'ntfy') return NtfyIcon;
		if (kind === 'discord') return DiscordIcon;
		return Webhook;
	}

	function targetDetail(target: AdminTargetView): string {
		if (target.kind === 'ntfy') return target.ntfy_topic ?? '';
		return target.url_display;
	}

	function eventSummary(target: AdminTargetView): string {
		const labels: string[] = [];
		if (target.events.approval_waiting) labels.push('Approvals');
		if (target.events.import_held) labels.push('Held');
		if (target.events.album_upgraded) labels.push('Upgrades');
		return labels.length > 0 ? labels.join(', ') : 'No events';
	}
</script>

{#snippet form(target: AdminTargetView | null)}
	<AdminNotificationTargetForm
		bind:this={openForm}
		{target}
		{ntfyServerConfigured}
		onsaved={saved}
		oncancel={() => (open = null)}
		onremove={target ? () => (removing = target) : undefined}
	/>
{/snippet}

<div>
	{#if testNote}
		<div class="mb-3 flex flex-wrap items-center gap-2" role="status">
			<StatusChip size="xs" tone={testNote.ok ? 'success' : 'error'}>{testNote.name}</StatusChip>
			<span class="text-sm text-muted">{testNote.message}</span>
		</div>
	{/if}

	<QueryBoundary query={targetsQuery} what="the admin notification targets">
		{#snippet children(answer)}
			<div class="space-y-3">
				{#if answer.targets.length === 0}
					<p class="text-sm text-muted">
						No admin targets yet. Add ntfy, Discord, or webhook destinations for approvals, held
						imports, and album upgrades.
					</p>
				{:else if phone.current}
					<ul class="dn-targets__list">
						{#each answer.targets as target (target.id)}
							{@const chip = targetStatusChip(target)}
							{@const errLine = describeDeliveryError(target.last_error_code)}
							{@const KindIcon = kindIcon(target.kind)}
							<li>
								{#if open === target.id}
									{@render form(target)}
								{:else}
									<div class="dn-targets__row">
										<div class="dn-targets__cell">
											<span class="dn-targets__name">{target.name}</span>
											<span
												class="dn-targets__sub inline-flex items-center gap-1.5"
												title={targetDetail(target)}
											>
												<KindIcon class="size-3.5 shrink-0" aria-hidden="true" />
												<span class="truncate">
													{kindLabel(target.kind)}<span aria-hidden="true">
														&nbsp;·&nbsp;
													</span>{targetDetail(target)}
												</span>
											</span>
											<span class="dn-targets__facts">
												{chip.label}<span aria-hidden="true">&nbsp;·&nbsp;</span>{eventSummary(
													target
												)}<span aria-hidden="true">&nbsp;·&nbsp;</span>Last sent {formatLastSent(
													target.last_sent_at
												)}
											</span>
											{#if errLine}
												<span class="text-xs text-warning">{errLine}</span>
											{/if}
										</div>
										<div class="flex shrink-0 items-center gap-1">
											<AsyncButton
												variant="ghost"
												size="sm"
												icon={Send}
												pending={testingId === target.id}
												aria-label="Test {target.name}"
												onclick={() => runTest(target)}
											>
												Test
											</AsyncButton>
											<Button
												variant="ghost"
												size="sm"
												icon={Pencil}
												aria-label="Edit {target.name}"
												onclick={() => openTarget(target.id)}
											>
												Edit
											</Button>
										</div>
									</div>
								{/if}
							</li>
						{/each}
					</ul>
				{:else}
					<div class="overflow-x-auto">
						<table class="dn-targets__table">
							<thead>
								<tr>
									<th scope="col">Name</th>
									<th scope="col">Channel</th>
									<th scope="col">Events</th>
									<th scope="col">Status</th>
									<th scope="col">Last sent</th>
									<th scope="col"><span class="sr-only">Actions</span></th>
								</tr>
							</thead>
							<tbody>
								{#each answer.targets as target (target.id)}
									{@const chip = targetStatusChip(target)}
									{@const errLine = describeDeliveryError(target.last_error_code)}
									{@const KindIcon = kindIcon(target.kind)}
									{#if open === target.id}
										<tr>
											<td colspan="6">{@render form(target)}</td>
										</tr>
									{:else}
										<tr>
											<td>
												<span class="dn-targets__cell">
													<span class="dn-targets__name">{target.name}</span>
													<span class="dn-targets__sub" title={targetDetail(target)}>
														{targetDetail(target)}
													</span>
													{#if errLine}
														<span class="text-xs text-warning">{errLine}</span>
													{/if}
												</span>
											</td>
											<td class="dn-targets__mono">
												<span class="inline-flex items-center gap-1.5">
													<KindIcon class="size-3.5 shrink-0" aria-hidden="true" />
													{kindLabel(target.kind)}
												</span>
											</td>
											<td class="text-sm text-muted">{eventSummary(target)}</td>
											<td><StatusChip size="xs" tone={chip.tone}>{chip.label}</StatusChip></td>
											<td class="dn-targets__mono">{formatLastSent(target.last_sent_at)}</td>
											<td class="dn-targets__acts">
												<div class="inline-flex items-center gap-1">
													<AsyncButton
														variant="ghost"
														size="sm"
														icon={Send}
														pending={testingId === target.id}
														aria-label="Test {target.name}"
														onclick={() => runTest(target)}
													>
														Test
													</AsyncButton>
													<Button
														variant="ghost"
														size="sm"
														icon={Pencil}
														aria-label="Edit {target.name}"
														onclick={() => openTarget(target.id)}
													>
														Edit
													</Button>
												</div>
											</td>
										</tr>
									{/if}
								{/each}
							</tbody>
						</table>
					</div>
				{/if}

				{#if open === NEW}
					{@render form(null)}
				{:else}
					<Button
						variant="outline"
						size="sm"
						icon={Plus}
						disabled={answer.targets.length >= answer.max_targets}
						title={answer.targets.length >= answer.max_targets
							? `${answer.max_targets} of ${answer.max_targets} targets. Remove one to add another.`
							: undefined}
						onclick={() => openTarget(NEW)}
					>
						Add target
					</Button>
				{/if}
			</div>
		{/snippet}
	</QueryBoundary>
</div>

<ConfirmDialog
	bind:open={
		() => removing !== null,
		(shown: boolean) => {
			if (!shown) removing = null;
		}
	}
	title="Remove {removing?.name ?? 'this target'}?"
	message="Unsent alerts queued for this target will be dropped."
	confirmLabel="Remove target"
	tone="danger"
	onconfirm={confirmRemove}
/>

<style>
	.dn-targets__table {
		width: 100%;
		border-collapse: collapse;
		font-size: 0.875rem;
	}
	.dn-targets__table th {
		padding: 0.375rem 0.5rem;
		border-bottom: 1px solid var(--dn-line);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		letter-spacing: 0.1em;
		text-align: left;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-targets__table td {
		padding: 0.5rem;
		border-bottom: 1px solid var(--dn-line);
		vertical-align: middle;
	}
	.dn-targets__mono {
		font-family: var(--font-mono);
		font-size: 0.8125rem;
		font-variant-numeric: tabular-nums;
		white-space: nowrap;
	}
	.dn-targets__acts {
		text-align: right;
		white-space: nowrap;
	}
	.dn-targets__cell {
		display: grid;
		gap: 0.125rem;
		min-width: 0;
	}
	.dn-targets__name {
		overflow-wrap: anywhere;
		font-family: var(--font-mono);
		font-size: 0.8125rem;
		font-weight: 600;
	}
	.dn-targets__sub {
		max-width: 20rem;
		overflow: hidden;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		color: var(--dn-muted);
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.dn-targets__list {
		display: grid;
		margin: 0;
		padding: 0;
		list-style: none;
	}
	.dn-targets__row {
		display: flex;
		align-items: flex-start;
		justify-content: space-between;
		gap: 0.75rem;
		padding: 0.625rem 0;
		border-bottom: 1px solid var(--dn-line);
	}
	.dn-targets__facts {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		letter-spacing: 0.04em;
		color: var(--dn-muted);
	}
</style>
