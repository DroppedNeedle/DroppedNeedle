<!--
	What is cached on disk, refreshing every library image, and clearing the
	cache: the Cached data row on Settings > Storage and cache. Refreshing and
	clearing act at once; clearing asks first. Cleared data is fetched again
	on demand.
-->
<script lang="ts">
	import { ApiError } from '$lib/api/errors';
	import {
		createClearCacheMutation,
		createPrecacheRunMutation,
		getCacheStatsQuery,
		type CacheClearBody
	} from '$lib/features/settings/queries/AdminCacheQueries.svelte';
	import { syncStatus } from '$lib/stores/syncStatus.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import ServiceErrorState from '$lib/ui/ServiceErrorState.svelte';
	import { formatBytes } from '$lib/utils/formatting';
	import { formatCount, providerLabel } from './diagnosticsDisplay';

	const statsQuery = getCacheStatsQuery();
	const clearMutation = createClearCacheMutation();
	const precacheMutation = createPrecacheRunMutation();

	let message = $state('');
	let messageType = $state<'success' | 'error'>('success');
	let clearTimer: ReturnType<typeof setTimeout> | null = null;

	const stats = $derived(statsQuery.data ?? null);
	const sources = $derived(
		[...(stats?.sources ?? [])].sort((a, b) =>
			providerLabel(a.source).localeCompare(providerLabel(b.source))
		)
	);
	const providerBytes = $derived(sources.reduce((sum, source) => sum + source.bytes, 0));

	export async function load() {
		await statsQuery.refetch();
	}

	function showMessage(text: string, type: 'success' | 'error') {
		message = text;
		messageType = type;
		if (clearTimer) clearTimeout(clearTimer);
		clearTimer = type === 'success' ? setTimeout(() => (message = ''), 5000) : null;
	}

	const PROMPTS = {
		provider_data: 'Clear all cached provider data and kept facts? They are fetched again.',
		covers: 'Clear the cached album covers and artist images? They are fetched again on demand.',
		speaker_audio:
			'Clear cached speaker FLAC files? Files currently streaming to a speaker stay pinned and are skipped.'
	} as const;

	// The clear waiting for the user to confirm it.
	let pending = $state<{ body: CacheClearBody; prompt: string } | null>(null);
	let confirming = $state(false);

	function clear(scope: keyof typeof PROMPTS) {
		pending = { body: { scope }, prompt: PROMPTS[scope] };
		confirming = true;
	}

	async function runClear() {
		if (!pending) return;
		const { body } = pending;
		try {
			const result = await clearMutation.mutateAsync(body);
			showMessage(result.message, 'success');
		} catch (error) {
			showMessage(error instanceof ApiError ? error.message : "Couldn't clear the cache", 'error');
		}
	}

	async function refreshImages() {
		try {
			await precacheMutation.mutateAsync();
			syncStatus.undismiss();
			syncStatus.checkStatus();
			showMessage(
				'Library image refresh started. Progress shows at the bottom of the page.',
				'success'
			);
		} catch (error) {
			showMessage(
				error instanceof ApiError && error.status === 409
					? 'A library image refresh is already running.'
					: error instanceof ApiError
						? error.message
						: "Couldn't start the refresh",
				'error'
			);
		}
	}
</script>

<div class="flex flex-col gap-4">
	<div>
		<QueryBoundary query={statsQuery} what="cache stats">
			{#snippet loading()}
				<div class="grid gap-3 lg:grid-cols-4">
					<div class="skeleton h-24 rounded-box"></div>
					<div class="skeleton h-24 rounded-box"></div>
					<div class="skeleton h-24 rounded-box"></div>
					<div class="skeleton h-24 rounded-box"></div>
				</div>
			{/snippet}
			{#snippet failed(error, retry)}
				{#if error instanceof ApiError && (error.status === 401 || error.status === 403)}
					<div role="alert" class="alert alert-warning mt-4">
						<span>Admin access is required to view cache statistics.</span>
					</div>
				{:else}
					<ServiceErrorState {error} what="cache stats" onretry={retry} />
				{/if}
			{/snippet}
			{#snippet children(data)}
				<div class="stats stats-vertical lg:stats-horizontal bg-base-100 mb-2 w-full">
					<div class="stat">
						<div class="stat-title">Provider data</div>
						<div class="stat-value tabular-nums text-primary">{formatCount(data.entries)}</div>
						<div class="stat-desc tabular-nums">
							{formatBytes(providerBytes)}, {formatCount(data.kept_facts)} kept facts
						</div>
					</div>
					<div class="stat">
						<div class="stat-title">Cached images</div>
						<div class="stat-value tabular-nums text-primary">{formatCount(data.cover_images)}</div>
						<div class="stat-desc tabular-nums">{formatBytes(data.cover_bytes)}</div>
					</div>
					<div class="stat">
						<div class="stat-title">Speaker audio cache</div>
						<div class="stat-value tabular-nums text-primary">
							{formatCount(data.speaker_audio_files)}
						</div>
						<div class="stat-desc tabular-nums">
							{formatBytes(data.speaker_audio_bytes)} of {formatBytes(
								data.speaker_audio_limit_bytes
							)}
						</div>
					</div>
					<div class="stat">
						<div class="stat-title">Database</div>
						<div class="stat-value tabular-nums text-primary">
							{formatBytes(data.database_bytes)}
						</div>
						<div class="stat-desc tabular-nums">Write-ahead log {formatBytes(data.wal_bytes)}</div>
					</div>
				</div>
				<p class="text-sm tabular-nums text-muted mb-6">
					Image limit {formatBytes(data.cover_limit_bytes)}
					({data.cover_limit_automatic ? 'automatic' : 'set in server config'})
				</p>

				{#if !data.provider_data_on}
					<div role="alert" class="alert alert-warning mb-6">
						<span>The provider data cache is off. Answers are fetched each time.</span>
					</div>
				{/if}

				{#if sources.length > 0}
					<div class="overflow-x-auto mb-6">
						<table class="table table-sm" aria-label="Provider data by source">
							<thead>
								<tr>
									<th scope="col">Source</th>
									<th scope="col" class="text-right">Rows</th>
									<th scope="col" class="text-right">Size</th>
								</tr>
							</thead>
							<tbody>
								{#each sources as source (source.source)}
									<tr>
										<td>{providerLabel(source.source)}</td>
										<td class="text-right tabular-nums">{formatCount(source.rows)}</td>
										<td class="text-right tabular-nums">{formatBytes(source.bytes)}</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				{/if}

				<div class="space-y-2 mb-6">
					<h4 class="dn-set-kicker">Library images</h4>
					<p class="text-sm text-muted">
						Fetches artist images, covers and page details for the whole library now, so pages load
						fast later. Runs in the background and skips what is cached.
					</p>
					<Button
						variant="outline"
						size="sm"
						onclick={refreshImages}
						loading={precacheMutation.isPending}
						disabled={syncStatus.isActive}
					>
						{syncStatus.isActive ? 'Refresh running' : 'Refresh library images'}
					</Button>
				</div>

				<div class="space-y-4">
					<h4 class="dn-set-kicker">Clear cache</h4>
					<div class="flex flex-wrap gap-2">
						<Button
							variant="outline"
							size="sm"
							onclick={() => clear('provider_data')}
							disabled={clearMutation.isPending}
						>
							Clear provider data
						</Button>
						<Button
							variant="outline"
							size="sm"
							onclick={() => clear('covers')}
							disabled={clearMutation.isPending}
						>
							Clear images
						</Button>
						<Button
							variant="outline"
							size="sm"
							onclick={() => clear('speaker_audio')}
							disabled={clearMutation.isPending}
						>
							Clear speaker audio
						</Button>
					</div>
				</div>
			{/snippet}
		</QueryBoundary>

		{#if message}
			<div
				role="status"
				class="alert mt-4"
				class:alert-success={messageType === 'success'}
				class:alert-error={messageType === 'error'}
			>
				<span>{message}</span>
			</div>
		{/if}
	</div>
</div>

<ConfirmDialog
	bind:open={confirming}
	title="Clear cache"
	message={pending?.prompt}
	confirmLabel="Clear"
	tone="danger"
	pending={clearMutation.isPending}
	onconfirm={runClear}
/>
