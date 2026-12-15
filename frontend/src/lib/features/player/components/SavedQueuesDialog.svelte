<script lang="ts">
	import { createUuid } from '$lib/utils/uuid';
	import { onDestroy } from 'svelte';
	import type { components } from '$lib/api/v3/openapi';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Modal from '$lib/ui/Modal.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Input from '$lib/ui/Input.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import { playerStore } from '../state/player.svelte';
	import {
		createRemoveSavedQueueMutation,
		createSaveQueueMutation,
		getSavedQueuesQuery,
		readSavedQueue
	} from '../queries/savedQueues';

	type Schemas = components['schemas'];
	let { onclose }: { onclose: () => void } = $props();
	let open = $state(true);
	let name = $state('');
	let error = $state('');
	let pending = $state(false);
	let draft: Schemas['SavedQueue'] | null = null;
	let flight: AbortController | null = null;
	onDestroy(() => flight?.abort());

	const list = getSavedQueuesQuery();
	const saveQueue = createSaveQueueMutation();
	const removeQueue = createRemoveSavedQueueMutation();
	const hasSaveableQueue = $derived(
		playerStore.currentIndex >= 0 &&
			playerStore.currentIndex < playerStore.queue.length &&
			playerStore.queue.length <= 10_000 &&
			playerStore.queue.every((track) => track.sourceType === 'local' && !track.isPreview)
	);

	async function run(action: (signal: AbortSignal, user: string) => Promise<void>) {
		const user = authStore.user?.id;
		if (!user || pending || playerStore.shared) return;
		const attempt = new AbortController();
		flight = attempt;
		pending = true;
		error = '';
		try {
			await action(attempt.signal, user);
		} catch (cause) {
			if (!attempt.signal.aborted && authStore.user?.id === user)
				error = cause instanceof Error ? cause.message : 'Could not update saved queues.';
		} finally {
			pending = false;
			flight = null;
		}
	}

	function save() {
		if (!name.trim() || !hasSaveableQueue) return;
		void run(async (signal, userId) => {
			if (!list.data) return;
			draft ??= {
				id: createUuid(),
				name: name.trim(),
				snapshot: {
					track_ids: playerStore.queue.map((track) => track.trackSourceId),
					cursor: playerStore.currentIndex,
					position_ms: Math.max(0, Math.round(playerStore.progress * 1000)),
					shuffle_order: playerStore.shuffleEnabled ? [...playerStore.shuffleOrder] : null,
					repeat: playerStore.repeatMode === 'queue' ? 'all' : playerStore.repeatMode
				}
			};
			await saveQueue.mutateAsync({ revision: list.data.revision, queue: draft, signal, userId });
			draft = null;
			name = '';
		});
	}

	function restore(summary: Schemas['SavedQueueSummary']) {
		void run(async (signal, user) => {
			const result = await readSavedQueue(summary, user, signal);
			if (signal.aborted || playerStore.shared || authStore.user?.id !== user) return;
			playerStore.restoreNamedQueue(result);
			if (result.missing)
				toastStore.show({
					message: `Skipped ${result.missing} unavailable ${result.missing === 1 ? 'track' : 'tracks'}.`,
					type: 'info'
				});
			onclose();
		});
	}

	function remove(id: string) {
		void run(async (signal, userId) => {
			if (!list.data) return;
			await removeQueue.mutateAsync({ id, revision: list.data.revision, signal, userId });
		});
	}
</script>

<Modal bind:open title="Saved queues" {onclose} closeButton>
	<QueryBoundary query={list} what="saved queues">
		<form
			class="mb-3 flex flex-wrap gap-2"
			onsubmit={(e) => {
				e.preventDefault();
				save();
			}}
		>
			<Input
				label="Queue name"
				placeholder="Queue name"
				maxlength={100}
				class="min-w-0 flex-1"
				bind:value={name}
				oninput={() => (draft = null)}
			/>
			<Button type="submit" size="sm" disabled={pending || !hasSaveableQueue || !name.trim()}>
				Save current queue
			</Button>
		</form>
		{#if !hasSaveableQueue}<p class="text-xs text-muted">
				Save a queue of up to 10,000 local tracks.
			</p>{/if}
		{#if error}
			<p role="alert" class="text-sm text-error">{error}</p>
			<Button
				size="sm"
				onclick={async () => {
					if ((await list.refetch()).isSuccess) error = '';
				}}
			>
				Refresh queues
			</Button>
		{/if}
		<ul class="divide-y divide-line">
			{#each list.data?.queues ?? [] as summary (summary.id)}
				<li class="flex items-center gap-2 py-2">
					<span class="min-w-0 flex-1 truncate">{summary.name}</span>
					<Button size="sm" disabled={pending} onclick={() => restore(summary)}>Restore</Button>
					<Button size="sm" variant="ghost" disabled={pending} onclick={() => remove(summary.id)}>
						Remove
					</Button>
				</li>
			{/each}
		</ul>
	</QueryBoundary>
</Modal>
