<script lang="ts">
	import JellyfinIcon from '$lib/media/icons/JellyfinIcon.svelte';
	import PlexIcon from '$lib/media/icons/PlexIcon.svelte';
	import { UserRound } from 'lucide-svelte';
	import { getImportCandidatesQuery } from '$lib/features/settings/queries/ImportCandidatesQuery.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { createImportUsersMutation } from '$lib/features/settings/queries/UserImportMutations.svelte';
	import { getApiUrl } from '$lib/api/api-utils';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import Tabs from '$lib/ui/Tabs.svelte';

	let { open = $bindable(false), onImported }: { open?: boolean; onImported?: () => void } =
		$props();

	let activeProvider = $state<'jellyfin' | 'plex'>('jellyfin');
	let selected = $state<string[]>([]);
	let broken = $state<string[]>([]);
	let resultMsg = $state<string | null>(null);
	let resultError = $state<string | null>(null);

	const candidatesQuery = getImportCandidatesQuery(
		() => activeProvider,
		() => open,
		() => authStore.user?.id
	);
	const candidates = $derived(candidatesQuery.data?.candidates ?? []);
	const importMutation = createImportUsersMutation();

	let wasOpen = false;
	$effect(() => {
		if (open && !wasOpen) {
			selected = [];
			resultMsg = null;
			resultError = null;
		}
		wasOpen = open;
	});

	function switchProvider(provider: 'jellyfin' | 'plex') {
		if (provider === activeProvider) return;
		activeProvider = provider;
		selected = [];
		resultMsg = null;
		resultError = null;
	}

	function toggle(uid: string) {
		selected = selected.includes(uid) ? selected.filter((u) => u !== uid) : [...selected, uid];
	}

	async function runImport() {
		resultMsg = null;
		resultError = null;
		try {
			const res = await importMutation.mutateAsync({
				provider: activeProvider,
				provider_uids: selected
			});
			const parts = [`${res.total_imported} imported`];
			if (res.conflicts.length)
				parts.push(`${res.conflicts.length} not imported: email already used by an account`);
			if (res.skipped.length) parts.push(`${res.skipped.length} skipped`);
			resultMsg = parts.join(', ');
			selected = [];
			onImported?.();
		} catch (e: unknown) {
			resultError = (e as { message?: string })?.message ?? 'Could not import users';
		}
	}

	function close() {
		open = false;
	}
</script>

<Modal
	bind:open
	title="Import Users"
	description="Pre-provision accounts from your media server. Each imported user signs in with their own Jellyfin or Plex login - no password is set here."
	size="lg"
>
	<Tabs
		tabs={[
			{ id: 'jellyfin' as const, label: 'Jellyfin' },
			{ id: 'plex' as const, label: 'Plex' }
		]}
		selected={activeProvider}
		onselect={switchProvider}
		label="Media server"
		idPrefix="import-users"
		panelClass="mt-4 max-h-80 overflow-y-auto space-y-1.5"
	>
		{#snippet tab(item)}
			{#if item.id === 'jellyfin'}
				<JellyfinIcon class="h-4 w-4 text-info" />
			{:else}
				<PlexIcon class="h-4 w-4 text-plex" />
			{/if}
			{item.label}
		{/snippet}

		<QueryBoundary
			query={candidatesQuery}
			what="accounts from this service"
			isEmpty={() => candidates.length === 0}
		>
			{#snippet loading()}
				<div class="space-y-1.5">
					{#each Array(3) as _, i (`import-skel-${i}`)}
						<div class="flex items-center gap-3 p-2.5 bg-base-300/40 rounded-box animate-pulse">
							<div class="w-5 h-5 rounded bg-base-300"></div>
							<div class="w-8 h-8 rounded-full bg-base-300"></div>
							<div class="flex-1">
								<div class="h-3.5 bg-base-300 rounded w-32"></div>
							</div>
						</div>
					{/each}
				</div>
			{/snippet}
			{#snippet empty()}
				<div class="text-center py-10 text-sm text-muted">
					No {activeProvider === 'plex' ? 'Plex' : 'Jellyfin'} accounts found. Check that this service
					is configured.
				</div>
			{/snippet}
			{#each candidates as candidate (candidate.provider_uid)}
				<label
					class="flex items-center gap-3 p-2.5 bg-base-300/30 rounded-box transition-colors {candidate.already_imported
						? 'text-muted'
						: 'hover:bg-base-300/50 cursor-pointer'}"
				>
					<input
						type="checkbox"
						class="checkbox checkbox-sm"
						checked={selected.includes(candidate.provider_uid)}
						disabled={candidate.already_imported}
						onchange={() => toggle(candidate.provider_uid)}
					/>
					<div
						class="w-8 h-8 rounded-full bg-primary/10 flex items-center justify-center shrink-0 overflow-hidden"
					>
						{#if candidate.avatar_url && !broken.includes(candidate.provider_uid)}
							<img
								src={getApiUrl(candidate.avatar_url)}
								alt={candidate.display_name}
								class="h-full w-full object-cover"
								onerror={() => (broken = [...broken, candidate.provider_uid])}
							/>
						{:else}
							<UserRound class="h-4 w-4 text-primary" aria-hidden="true" />
						{/if}
					</div>
					<div class="flex-1 min-w-0">
						<p class="text-sm font-medium truncate">{candidate.display_name}</p>
						{#if candidate.email}
							<p class="text-xs text-muted truncate">{candidate.email}</p>
						{/if}
					</div>
					{#if candidate.already_imported}
						<span class="badge badge-ghost badge-sm shrink-0">Already imported</span>
					{/if}
				</label>
			{/each}
		</QueryBoundary>
	</Tabs>

	{#if resultMsg}
		<div class="alert alert-success py-2 text-sm mt-3">{resultMsg}</div>
	{/if}
	{#if resultError}
		<div class="alert alert-error py-2 text-sm mt-3">{resultError}</div>
	{/if}

	{#snippet actions()}
		<Button variant="ghost" size="sm" onclick={close}>Close</Button>
		<Button
			variant="primary"
			size="sm"
			loading={importMutation.isPending}
			disabled={selected.length === 0}
			onclick={() => void runImport()}
		>
			Import{selected.length > 0 ? ` ${selected.length}` : ''}
		</Button>
	{/snippet}
</Modal>
