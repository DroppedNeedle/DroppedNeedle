<!--
	Settings > Home and look, below the site CSS: the CSS themes people on
	this server have chosen to share, for moderation. An admin can review a
	shared theme's CSS, disable it so it leaves every shared list and cannot
	be shared again, or delete it. Private themes never appear here, and
	disabling or deleting one leaves its owner's current CSS and save
	history untouched.
-->
<script lang="ts">
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import { formatRelativeTime } from '$lib/utils/formatting';
	import {
		adminCssThemeError,
		createDeleteAdminCssThemeMutation,
		createDisableAdminCssThemeMutation,
		getAdminCssThemeQuery,
		getAdminCssThemesQuery,
		type AdminCssThemeSummary
	} from '$lib/features/settings/queries/appearance.svelte';

	const themes = getAdminCssThemesQuery();
	const disableMutation = createDisableAdminCssThemeMutation();
	const deleteMutation = createDeleteAdminCssThemeMutation();

	let reviewTarget = $state<AdminCssThemeSummary | null>(null);
	let pendingDelete = $state<AdminCssThemeSummary | null>(null);

	const review = getAdminCssThemeQuery(() => reviewTarget?.id ?? null);
	const busy = $derived(disableMutation.isPending || deleteMutation.isPending);

	async function disable(theme: AdminCssThemeSummary): Promise<void> {
		try {
			await disableMutation.mutateAsync(theme.id);
			toastStore.show({ message: `Disabled "${theme.name}".`, type: 'success' });
		} catch (error) {
			toastStore.show({ message: adminCssThemeError(error), type: 'error' });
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

<section aria-label="Shared CSS themes" class="mt-8">
	<h3 class="text-base font-semibold">Shared CSS themes</h3>
	<p class="mt-1 text-sm text-muted">
		Themes people have chosen to share with everyone signed in. Private themes never appear here.
		Disabling or deleting a shared theme leaves its owner's current CSS and save history as they
		are.
	</p>
	<QueryBoundary query={themes} what="shared CSS themes">
		{#snippet loading()}
			<ul class="css-rail-list mt-2" aria-label="Loading shared CSS themes">
				{#each [1, 2] as row (row)}
					<li class="css-history-row" aria-hidden="true">
						<span class="min-w-0 flex-1 space-y-1.5">
							<span class="skeleton block h-4 w-28 rounded"></span>
							<span class="skeleton block h-3 w-20 rounded"></span>
						</span>
						<span class="flex shrink-0 items-center gap-1">
							<span class="skeleton h-8 w-16 rounded"></span>
							<span class="skeleton h-8 w-16 rounded"></span>
							<span class="skeleton h-8 w-16 rounded"></span>
						</span>
					</li>
				{/each}
			</ul>
		{/snippet}
		{#snippet empty()}
			<p class="py-3 text-sm text-muted">No CSS themes are shared on this server yet.</p>
		{/snippet}
		{#snippet children(list)}
			<ul class="css-rail-list mt-2" aria-label="Shared CSS themes">
				{#each list as theme (theme.id)}
					<li class="css-history-row">
						<span class="min-w-0 flex-1">
							<span class="block truncate text-sm" title={theme.name}>{theme.name}</span>
							<span class="block font-mono text-xs text-muted tabular-nums">
								{theme.owner_display_name}<span aria-hidden="true">
									&nbsp;·&nbsp;
								</span>{theme.length.toLocaleString()}
								{theme.length === 1 ? 'char' : 'chars'}<span aria-hidden="true">
									&nbsp;·&nbsp;
								</span>{formatRelativeTime(new Date(theme.updated_at))}{#if theme.disabled}<span
										aria-hidden="true"
									>
										&nbsp;·&nbsp;
									</span><span class="text-warning">Disabled</span>{/if}
							</span>
						</span>
						<span class="flex shrink-0 items-center gap-1">
							<Button
								variant="ghost"
								size="sm"
								disabled={busy}
								aria-label="Review {theme.name}"
								onclick={() => (reviewTarget = theme)}
							>
								Review
							</Button>
							<Button
								variant="outline"
								size="sm"
								disabled={busy || theme.disabled}
								aria-label="Disable {theme.name}"
								onclick={() => void disable(theme)}
							>
								Disable
							</Button>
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
</section>

<Modal
	bind:open={
		() => reviewTarget !== null,
		(open) => {
			if (!open) reviewTarget = null;
		}
	}
	title={reviewTarget ? `Review "${reviewTarget.name}"` : 'Review CSS theme'}
	size="lg"
>
	<QueryBoundary query={review} what="the shared theme">
		{#snippet children(theme)}
			<p class="font-mono text-xs text-muted tabular-nums">
				{theme.owner_display_name}<span aria-hidden="true"> &nbsp;·&nbsp; </span>revision {theme.revision}<span
					aria-hidden="true"
				>
					&nbsp;·&nbsp;
				</span>{formatRelativeTime(new Date(theme.updated_at))}{#if theme.disabled}<span
						aria-hidden="true"
					>
						&nbsp;·&nbsp;
					</span><span class="text-warning">Disabled</span>{/if}
			</p>
			<pre class="mt-3 max-h-96 overflow-auto font-mono text-xs whitespace-pre">{theme.css}</pre>
		{/snippet}
	</QueryBoundary>
</Modal>

<ConfirmDialog
	bind:open={
		() => pendingDelete !== null,
		(open) => {
			if (!open) pendingDelete = null;
		}
	}
	title="Delete shared CSS theme?"
	message={pendingDelete
		? `Delete "${pendingDelete.name}"? Its owner and anyone who applied it keep their current CSS.`
		: ''}
	confirmLabel="Delete"
	tone="danger"
	pending={deleteMutation.isPending}
	onconfirm={confirmDelete}
/>
