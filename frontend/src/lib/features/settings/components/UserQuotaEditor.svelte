<script lang="ts">
	import {
		getUserQuotaQuery,
		createSaveUserQuotaMutation,
		type UserQuotaOverride,
		type UserQuotaResponse
	} from '$lib/features/settings/queries/UserQuotaQueries.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Field from '$lib/ui/Field.svelte';
	import Input from '$lib/ui/Input.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import { createSettingsSection, pickQuery } from '$lib/ui/settingsSection.svelte';

	interface Props {
		userId: string;
		displayName: string;
	}

	let { userId, displayName }: Props = $props();

	// A number input binds a number, or null once cleared.
	type QuotaForm = Record<keyof UserQuotaOverride, string | number | null>;

	// blank (null) = inherit the global default; anything that is not a whole
	// number from 0 counts as blank
	function parsed(value: string | number | null | undefined): number | null {
		if (value === null || value === undefined || value === '') return null;
		const n = typeof value === 'number' ? value : Number(String(value).trim());
		return Number.isFinite(n) && n >= 0 ? Math.floor(n) : null;
	}

	function override(form: Partial<QuotaForm>): Required<UserQuotaOverride> {
		return {
			request_quota_count: parsed(form.request_quota_count),
			request_quota_days: parsed(form.request_quota_days),
			storage_quota_gb: parsed(form.storage_quota_gb)
		};
	}

	const quotaQuery = getUserQuotaQuery(
		() => userId,
		() => true
	);
	const save = createSaveUserQuotaMutation();
	const section = createSettingsSection<QuotaForm>(
		pickQuery(quotaQuery, (answer) => override(answer.quota_override)),
		{
			mutateAsync: async (form) =>
				override((await save.mutateAsync({ userId, override: override(form) })).quota_override),
			get isPending() {
				return save.isPending;
			}
		},
		{
			normalize: override,
			get savedMessage() {
				return `Quota saved for ${displayName}.`;
			},
			// On Settings > Users the page's bar says whose quota is unsaved.
			name: () => `${displayName}'s quota`
		}
	);

	/** The section, for closing this editor through `confirmDiscard`. */
	export const form = section;

	const tones = { success: 'text-success', error: 'text-error', info: 'text-muted' };

	function usedPercent(used: number, cap: number): number {
		return cap > 0 ? Math.min(100, (used / cap) * 100) : 0;
	}

	function storageGbUsed(d: UserQuotaResponse): number {
		return d.storage_bytes / 1024 ** 3;
	}
</script>

<div class="space-y-3 py-3">
	<QueryBoundary query={section} what="this user's quota">
		{#snippet children(draft)}
			{@const d = quotaQuery.data}
			{#if d?.exempt}
				<p class="text-xs text-muted">
					Admin and trusted accounts are exempt from per-user quotas (the global storage cap still
					applies).
				</p>
			{:else if d}
				<div class="grid gap-3 sm:grid-cols-2">
					<div class="space-y-1">
						<p class="text-xs tabular-nums text-muted">
							Requests: {d.requests_in_window}
							{#if d.effective_request_quota_count > 0}
								of {d.effective_request_quota_count} per {d.effective_request_quota_days} days
							{:else}
								in the last {d.effective_request_quota_days} days (no limit)
							{/if}
						</p>
						{#if d.effective_request_quota_count > 0}
							<progress
								class="progress w-full {usedPercent(
									d.requests_in_window,
									d.effective_request_quota_count
								) >= 100
									? 'progress-error'
									: 'progress-primary'}"
								value={usedPercent(d.requests_in_window, d.effective_request_quota_count)}
								max="100"
								aria-label="Request quota used"
							></progress>
						{/if}
					</div>
					<div class="space-y-1">
						<p class="text-xs tabular-nums text-muted">
							Downloads: {storageGbUsed(d).toFixed(1)} GB
							{#if d.effective_storage_quota_gb > 0}
								of {d.effective_storage_quota_gb} GB
							{:else}
								(no limit)
							{/if}
						</p>
						{#if d.effective_storage_quota_gb > 0}
							<progress
								class="progress w-full {usedPercent(
									storageGbUsed(d),
									d.effective_storage_quota_gb
								) >= 100
									? 'progress-error'
									: 'progress-primary'}"
								value={usedPercent(storageGbUsed(d), d.effective_storage_quota_gb)}
								max="100"
								aria-label="Storage quota used"
							></progress>
						{/if}
					</div>
				</div>
			{/if}

			<div class="flex flex-wrap items-end gap-2">
				<Field label="Requests">
					{#snippet children(control)}
						<Input
							{...control}
							label="Requests"
							type="number"
							size="sm"
							min="0"
							class="w-24"
							placeholder="default"
							bind:value={draft.request_quota_count}
						/>
					{/snippet}
				</Field>
				<Field label="Window (days)">
					{#snippet children(control)}
						<Input
							{...control}
							label="Window (days)"
							type="number"
							size="sm"
							min="1"
							class="w-24"
							placeholder="default"
							bind:value={draft.request_quota_days}
						/>
					{/snippet}
				</Field>
				<Field label="Storage (GB)">
					{#snippet children(control)}
						<Input
							{...control}
							label="Storage (GB)"
							type="number"
							size="sm"
							min="0"
							class="w-28"
							placeholder="default"
							bind:value={draft.storage_quota_gb}
						/>
					{/snippet}
				</Field>
				{#if !section.bar.joined}
					<Button
						variant="primary"
						size="sm"
						class="mb-1"
						loading={section.saving}
						disabled={!section.dirty}
						onclick={section.save}
					>
						Save
					</Button>
				{/if}
			</div>
			{#if section.status && !section.bar.joined}
				<p class="text-xs {tones[section.status.tone]}" role="status">
					{section.status.message}
				</p>
			{/if}
			<p class="text-xs text-muted">Blank = use the global default. 0 = unlimited.</p>
		{/snippet}
	</QueryBoundary>
</div>
