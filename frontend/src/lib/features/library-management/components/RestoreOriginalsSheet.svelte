<script lang="ts">
	import { goto } from '$app/navigation';
	import { Info, Undo2 } from 'lucide-svelte';

	import { createLibraryManagementBaselineRestorePreviewMutation } from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
	import { rememberLibraryManagementPreviewToken } from '$lib/features/library-management/queries/LibraryManagementPreviewTokens';
	import { getLibraryManagementSettingsQuery } from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import { getTargetLibrarySettingsQuery } from '$lib/features/library-management/queries/LibraryPolicyQueries.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { createUuid } from '$lib/utils/uuid';

	interface Props {
		open: boolean;
		onpreviewcreated?: (jobId: string) => void;
	}

	let { open = $bindable(false), onpreviewcreated }: Props = $props();

	const settingsQuery = getLibraryManagementSettingsQuery(
		() => authStore.user?.id,
		() => open && authStore.isAdmin
	);
	const policyQuery = getTargetLibrarySettingsQuery(() => open && authStore.isAdmin);
	const restorePreview = createLibraryManagementBaselineRestorePreviewMutation();

	let selectedRootId = $state('__all__');
	let errorMessage = $state<string | null>(null);

	const roots = $derived(policyQuery.data?.library_roots ?? []);
	const rootOptions = $derived([
		{ value: '__all__', label: 'Whole library' },
		...roots.map((root) => ({ value: root.id, label: root.label || root.path }))
	]);

	$effect(() => {
		if (open) errorMessage = null;
	});

	async function startRestorePreview(): Promise<void> {
		const settingsRevision = settingsQuery.data?.settings_revision;
		const policyRevision = policyQuery.data?.policy_revision;
		if (!settingsRevision || !policyRevision) {
			errorMessage = 'Library settings are still loading. Try again in a moment.';
			return;
		}
		errorMessage = null;
		try {
			const created = await restorePreview.mutateAsync({
				selection:
					selectedRootId === '__all__'
						? { kind: 'roots', ids: roots.map((root) => root.id) }
						: { kind: 'roots', ids: [selectedRootId] },
				expected_settings_revision: settingsRevision,
				expected_policy_revision: policyRevision,
				idempotency_key: createUuid()
			});
			rememberLibraryManagementPreviewToken(created.job_id, created.preview_token);
			open = false;
			if (onpreviewcreated) {
				onpreviewcreated(created.job_id);
			} else {
				await goto(
					withBasePath(`/library/management/previews/${encodeURIComponent(created.job_id)}`)
				);
			}
		} catch (error) {
			errorMessage =
				error instanceof Error && error.message
					? error.message
					: 'Could not prepare a restore preview.';
		}
	}
</script>

<Modal
	bind:open
	size="sheet"
	title="Restore originals"
	description="Return organized albums to their saved pre-organization paths, tags, and artwork."
	icon={Undo2}
	closeButton
	focusTitle
	dismissible={!restorePreview.isPending}
>
	<div class="space-y-5 p-4 md:p-6">
		<Card variant="bordered" padding="md">
			<div class="flex items-start gap-3 text-sm">
				<Info class="mt-0.5 size-4 shrink-0 text-info" aria-hidden="true" />
				<div class="space-y-1">
					<p class="font-medium text-title">Safe and reversible</p>
					<p class="text-muted">
						You will review every album before any file moves. Files changed outside DroppedNeedle
						are left as they are.
					</p>
				</div>
			</div>
		</Card>

		<div class="max-w-md">
			<SelectField
				label="Which folders to restore"
				options={rootOptions}
				bind:value={selectedRootId}
			/>
		</div>

		{#if errorMessage}
			<div class="alert alert-error text-sm" role="alert">{errorMessage}</div>
		{/if}
	</div>

	{#snippet actions()}
		<Button variant="ghost" disabled={restorePreview.isPending} onclick={() => (open = false)}>
			Cancel
		</Button>
		<AsyncButton
			variant="primary"
			pending={restorePreview.isPending}
			pendingLabel="Preparing preview..."
			onclick={startRestorePreview}
		>
			Review restore plan
		</AsyncButton>
	{/snippet}
</Modal>
