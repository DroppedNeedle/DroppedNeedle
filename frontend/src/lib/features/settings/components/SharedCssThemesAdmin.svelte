<!--
	Settings > Home and look, below the site CSS: the CSS themes people on
	this server have chosen to share, for moderation. An admin can review a
	shared theme's CSS in a read-only modal, disable or re-enable it, or
	delete it, each confirmed first. Private themes never appear here, and
	moderation leaves everyone's current CSS and save history untouched.
-->
<script lang="ts">
	import { TriangleAlert } from 'lucide-svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { formatRelativeTime } from '$lib/utils/formatting';
	import {
		adminCssThemeError,
		createDeleteAdminCssThemeMutation,
		createDisableAdminCssThemeMutation,
		createEnableAdminCssThemeMutation,
		getAdminCssThemeQuery,
		getAdminCssThemesQuery,
		type AdminCssThemeSummary
	} from '$lib/features/settings/queries/appearance.svelte';

	const themes = getAdminCssThemesQuery();
	const disableMutation = createDisableAdminCssThemeMutation();
	const enableMutation = createEnableAdminCssThemeMutation();
	const deleteMutation = createDeleteAdminCssThemeMutation();

	let reviewTarget = $state<AdminCssThemeSummary | null>(null);
	let pendingDisable = $state<AdminCssThemeSummary | null>(null);
	let pendingEnable = $state<AdminCssThemeSummary | null>(null);
	let pendingDelete = $state<AdminCssThemeSummary | null>(null);

	const review = getAdminCssThemeQuery(() => reviewTarget?.id ?? null);
	const busy = $derived(
		disableMutation.isPending || enableMutation.isPending || deleteMutation.isPending
	);

	async function confirmDisable(): Promise<void> {
		if (!pendingDisable) return;
		const target = pendingDisable;
		try {
			await disableMutation.mutateAsync(target.id);
			pendingDisable = null;
			toastStore.show({ message: `Disabled "${target.name}".`, type: 'success' });
		} catch (error) {
			throw new Error(adminCssThemeError(error), { cause: error });
		}
	}

	async function confirmEnable(): Promise<void> {
		if (!pendingEnable) return;
		const target = pendingEnable;
		try {
			await enableMutation.mutateAsync(target.id);
			pendingEnable = null;
			toastStore.show({ message: `Re-enabled "${target.name}".`, type: 'success' });
		} catch (error) {
			throw new Error(adminCssThemeError(error), { cause: error });
		}
	}

	async function confirmDelete(): Promise<void> {
		if (!pendingDelete) return;
		const target = pendingDelete;
		try {
			await deleteMutation.mutateAsync(target.id);
			pendingDelete = null;
			toastStore.show({ message: `Deleted "${target.name}".`, type: 'success' });
		} catch (error) {
			throw new Error(adminCssThemeError(error), { cause: error });
		}
	}
</script>

<Card variant="bordered" padding="md" class="mt-6">
	<div class="dn-shared-themes__head">
		<h4 class="dn-set-kicker">Shared CSS themes</h4>
		{#if themes.data}
			<span class="dn-shared-themes__count">
				{themes.data.length}
				{themes.data.length === 1 ? 'theme' : 'themes'}
			</span>
		{/if}
	</div>
	<p class="mt-1 text-sm text-muted">
		Themes people chose to share with everyone signed in. Private themes stay hidden, and active CSS
		and save history never change.
	</p>
	<QueryBoundary query={themes} what="shared CSS themes">
		{#snippet loading()}
			<ul class="dn-shared-themes__list" aria-label="Loading shared CSS themes">
				{#each [1, 2] as row (row)}
					<li class="dn-shared-themes__row" aria-hidden="true">
						<span class="min-w-0 flex-1 space-y-1.5">
							<span class="skeleton block h-4 w-32 rounded"></span>
							<span class="skeleton block h-3 w-40 rounded"></span>
						</span>
						<span class="dn-shared-themes__actions">
							<span class="skeleton h-8 w-16 rounded"></span>
							<span class="skeleton h-8 w-20 rounded"></span>
							<span class="skeleton h-8 w-16 rounded"></span>
						</span>
					</li>
				{/each}
			</ul>
		{/snippet}
		{#snippet empty()}
			<p class="pt-3 text-sm text-muted">No CSS themes are shared on this server yet.</p>
		{/snippet}
		{#snippet children(list)}
			<ul class="dn-shared-themes__list" aria-label="Shared CSS themes">
				{#each list as theme (theme.id)}
					<li class="dn-shared-themes__row">
						<span class="min-w-0 flex-1">
							<span class="flex min-w-0 items-center gap-2">
								<span class="min-w-0 truncate text-sm font-medium" title={theme.name}>
									{theme.name}
								</span>
								{#if theme.disabled}
									<StatusChip size="xs" tone="warning" icon={TriangleAlert} class="shrink-0">
										Disabled
									</StatusChip>
								{/if}
							</span>
							<span class="block font-mono text-xs text-muted tabular-nums">
								{theme.owner_display_name}<span aria-hidden="true">
									&nbsp;·&nbsp;
								</span>{theme.length.toLocaleString()}
								{theme.length === 1 ? 'char' : 'chars'}<span aria-hidden="true">
									&nbsp;·&nbsp;
								</span>{formatRelativeTime(new Date(theme.updated_at))}
							</span>
						</span>
						<span class="dn-shared-themes__actions">
							<Button
								variant="ghost"
								size="sm"
								disabled={busy}
								aria-label="Review {theme.name}"
								onclick={() => (reviewTarget = theme)}
							>
								Review
							</Button>
							{#if theme.disabled}
								<Button
									variant="outline"
									size="sm"
									disabled={busy}
									aria-label="Re-enable {theme.name}"
									onclick={() => (pendingEnable = theme)}
								>
									Re-enable
								</Button>
							{:else}
								<Button
									variant="outline"
									size="sm"
									disabled={busy}
									aria-label="Disable {theme.name}"
									onclick={() => (pendingDisable = theme)}
								>
									Disable
								</Button>
							{/if}
							<Button
								variant="danger-outline"
								size="sm"
								disabled={busy}
								aria-label="Delete {theme.name}"
								onclick={() => (pendingDelete = theme)}
							>
								Delete
							</Button>
						</span>
					</li>
				{/each}
			</ul>
		{/snippet}
	</QueryBoundary>
</Card>

<Modal
	bind:open={
		() => reviewTarget !== null,
		(open) => {
			if (!open) reviewTarget = null;
		}
	}
	title={reviewTarget ? `Review "${reviewTarget.name}"` : 'Review CSS theme'}
	size="lg"
	closeButton
	focusTitle
	onclose={() => (reviewTarget = null)}
>
	<QueryBoundary query={review} what="the shared theme">
		{#snippet children(theme)}
			<div class="flex flex-wrap items-center gap-2">
				<p class="font-mono text-xs text-muted tabular-nums">
					{theme.owner_display_name}<span aria-hidden="true"> &nbsp;·&nbsp; </span>rev
					{theme.revision}<span aria-hidden="true"> &nbsp;·&nbsp; </span>{formatRelativeTime(
						new Date(theme.updated_at)
					)}
				</p>
				{#if theme.disabled}
					<StatusChip size="xs" tone="warning" icon={TriangleAlert}>Disabled</StatusChip>
				{/if}
			</div>
			<pre
				class="mt-3 max-h-[60vh] overflow-auto rounded-field border border-line bg-base-100 p-3 font-mono text-xs whitespace-pre">{theme.css}</pre>
		{/snippet}
	</QueryBoundary>
</Modal>

<ConfirmDialog
	bind:open={
		() => pendingDisable !== null,
		(open) => {
			if (!open) pendingDisable = null;
		}
	}
	title="Disable shared CSS theme?"
	message={pendingDisable
		? `Disable "${pendingDisable.name}"? It leaves every shared list and its owner cannot re-share it until an admin re-enables it. Active CSS and save history stay untouched.`
		: ''}
	confirmLabel="Disable"
	tone="warning"
	pending={disableMutation.isPending}
	onconfirm={confirmDisable}
/>

<ConfirmDialog
	bind:open={
		() => pendingEnable !== null,
		(open) => {
			if (!open) pendingEnable = null;
		}
	}
	title="Re-enable shared CSS theme?"
	message={pendingEnable
		? `Re-enable "${pendingEnable.name}"? It returns to every shared list. Active CSS and save history stay untouched.`
		: ''}
	confirmLabel="Re-enable"
	tone="primary"
	pending={enableMutation.isPending}
	onconfirm={confirmEnable}
/>

<ConfirmDialog
	bind:open={
		() => pendingDelete !== null,
		(open) => {
			if (!open) pendingDelete = null;
		}
	}
	title="Delete shared CSS theme?"
	message={pendingDelete
		? `Delete "${pendingDelete.name}"? Its owner and anyone who applied it keep their current CSS and save history.`
		: ''}
	confirmLabel="Delete"
	tone="danger"
	pending={deleteMutation.isPending}
	onconfirm={confirmDelete}
/>

<style>
	.dn-shared-themes__head {
		display: flex;
		align-items: baseline;
		justify-content: space-between;
		gap: 0.75rem;
	}
	.dn-shared-themes__count {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.1em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-shared-themes__list {
		display: flex;
		flex-direction: column;
		margin-top: 0.75rem;
		border-top: 1px solid var(--dn-line);
	}
	.dn-shared-themes__row {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		padding: 0.625rem 0;
	}
	.dn-shared-themes__row + .dn-shared-themes__row {
		border-top: 1px solid var(--dn-line);
	}
	.dn-shared-themes__actions {
		display: flex;
		flex-shrink: 0;
		align-items: center;
		gap: 0.375rem;
	}
	@media (max-width: 639px) {
		.dn-shared-themes__row {
			flex-direction: column;
			align-items: stretch;
			gap: 0.5rem;
		}
		.dn-shared-themes__actions {
			display: grid;
			grid-template-columns: repeat(3, minmax(0, 1fr));
			gap: 0.5rem;
		}
		.dn-shared-themes__actions :global(.btn) {
			min-height: 2.75rem;
			width: 100%;
		}
	}
</style>
