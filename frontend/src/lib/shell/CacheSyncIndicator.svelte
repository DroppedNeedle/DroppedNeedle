<script lang="ts">
	import { syncStatus } from '$lib/stores/syncStatus.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import {
		Users,
		Disc3,
		Image,
		LoaderCircle,
		Check,
		TriangleAlert,
		X,
		Search,
		Minus,
		ChevronUp
	} from 'lucide-svelte';

	const phaseIcons: Record<string, typeof Users> = {
		artists: Users,
		discovery: Search,
		albums: Disc3,
		audiodb_prewarm: Image
	};

	let PhaseIcon = $derived(
		syncStatus.phase ? (phaseIcons[syncStatus.phase] ?? LoaderCircle) : LoaderCircle
	);

	let stopping = $state(false);

	async function stop() {
		stopping = true;
		try {
			await syncStatus.cancelSync();
		} finally {
			stopping = false;
		}
	}

	let isComplete = $derived(!syncStatus.isActive && !syncStatus.error && syncStatus.showIndicator);

	let pillLabel = $derived.by(() => {
		if (isComplete) return 'Sync Complete';
		if (syncStatus.error) return 'Sync Failed';
		return `${syncStatus.phaseLabel}… ${syncStatus.progress}%`;
	});
</script>

{#if syncStatus.showIndicator}
	<div
		class="dn-float-indicator fixed right-4 z-40 w-80 max-w-[calc(100vw-2rem)]"
		class:dn-float-indicator--player={playerStore.isPlayerVisible}
		role="status"
		aria-live="polite"
		aria-label="Library sync progress"
	>
		{#if syncStatus.isMinimized}
			<!-- Minimized pill -->
			<div class="flex justify-end">
				<Button
					variant="neutral"
					size="sm"
					pill
					class="max-w-full animate-slide-in-right"
					onclick={() => syncStatus.expand()}
					aria-label="Expand sync progress"
				>
					<span class="shrink-0" aria-hidden="true">
						{#if isComplete}
							<Check class="h-3.5 w-3.5 text-success" />
						{:else if syncStatus.error}
							<TriangleAlert class="h-3.5 w-3.5 text-error" />
						{:else}
							<PhaseIcon
								class="h-3.5 w-3.5 text-primary {syncStatus.isActive ? 'animate-pulse' : ''}"
							/>
						{/if}
					</span>
					<span
						class="text-xs font-medium tabular-nums truncate"
						class:text-success={isComplete}
						class:text-error={syncStatus.error}
					>
						{pillLabel}
					</span>
					<ChevronUp class="h-3.5 w-3.5 text-muted shrink-0" aria-hidden="true" />
				</Button>
			</div>
		{:else}
			<Card variant="bordered" padding="md" class="border-edge animate-slide-in-right">
				<div class="flex items-center justify-between gap-2 mb-3">
					<div class="flex items-center gap-2.5 min-w-0">
						{#if isComplete}
							<div class="bg-success/15 rounded-full p-1.5 shrink-0">
								<Check class="h-4 w-4 text-success" />
							</div>
							<span class="font-semibold text-sm text-success">Sync Complete</span>
						{:else if syncStatus.error}
							<div class="bg-error/15 rounded-full p-1.5 shrink-0">
								<TriangleAlert class="h-4 w-4 text-error" />
							</div>
							<span class="font-semibold text-sm text-error">Sync Failed</span>
						{:else}
							<div class="bg-primary/10 rounded-full p-1.5 shrink-0">
								<PhaseIcon
									class="h-4 w-4 text-primary {syncStatus.isActive ? 'animate-pulse' : ''}"
								/>
							</div>
							<div class="min-w-0">
								<span class="font-semibold text-sm">{syncStatus.phaseLabel}</span>
								{#if syncStatus.phaseNumber > 0}
									<span class="text-xs font-mono tabular-nums text-muted ml-1">
										{syncStatus.phaseNumber}/{syncStatus.totalPhases}
									</span>
								{/if}
							</div>
						{/if}
					</div>
					<div class="flex items-center gap-0.5 shrink-0">
						<IconButton
							size="xs"
							icon={Minus}
							label="Minimize sync progress"
							onclick={() => syncStatus.minimize()}
						/>
						<IconButton
							size="xs"
							icon={X}
							label="Dismiss notification"
							onclick={() => syncStatus.dismiss()}
						/>
					</div>
				</div>

				{#if syncStatus.isActive}
					<div
						class="w-full bg-base-300 rounded-full h-1.5 mb-2 overflow-hidden"
						role="progressbar"
						aria-valuenow={syncStatus.progress}
						aria-valuemin={0}
						aria-valuemax={100}
						aria-label="{syncStatus.phaseLabel} progress"
					>
						<div
							class="h-full rounded-full bg-primary transition-all duration-700 ease-out"
							style="width: {syncStatus.progress}%"
						></div>
					</div>

					<div class="flex justify-between items-center text-xs tabular-nums text-muted">
						{#if syncStatus.totalItems === 0}
							<span class="inline-flex items-center gap-1">
								<Check class="h-3.5 w-3.5 text-success" aria-hidden="true" />
								Cached
							</span>
						{:else}
							<span>{syncStatus.processedItems} / {syncStatus.totalItems}</span>
							<span>{syncStatus.progress}%</span>
						{/if}
					</div>

					{#if syncStatus.currentItem}
						<div class="text-xs text-muted truncate mt-1">
							{syncStatus.currentItem}
						</div>
					{/if}

					{#if authStore.isTrusted}
						<div class="flex justify-end mt-2">
							<Button variant="danger-outline" size="xs" loading={stopping} onclick={stop}>
								Stop
							</Button>
						</div>
					{/if}
				{/if}

				{#if syncStatus.error}
					<p class="text-xs text-error truncate mt-1">{syncStatus.error}</p>
				{/if}
			</Card>
		{/if}
	</div>
{/if}

<style>
	.dn-float-indicator {
		bottom: calc(var(--ms-bottom-nav-offset) + 0.75rem);
	}
	.dn-float-indicator--player {
		bottom: calc(var(--ms-bottom-nav-offset) + var(--ms-player-clearance) + 0.5rem);
	}
	@keyframes slide-in-right {
		from {
			opacity: 0;
			transform: translateX(110%);
		}
		to {
			opacity: 1;
			transform: translateX(0);
		}
	}
	.dn-float-indicator :global(.animate-slide-in-right) {
		animation: slide-in-right 0.35s cubic-bezier(0.16, 1, 0.3, 1);
	}
</style>
