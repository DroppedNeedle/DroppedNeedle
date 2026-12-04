<script lang="ts">
	import { Check, Shield, TriangleAlert } from 'lucide-svelte';

	import type {
		LibraryManagementUndoBlockedBundle,
		LibraryManagementUndoCleanBundle
	} from '$lib/features/library-management/queries/types';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Modal from '$lib/ui/Modal.svelte';

	interface Props {
		open: boolean;
		blockedBundles: LibraryManagementUndoBlockedBundle[];
		cleanBundles: LibraryManagementUndoCleanBundle[];
		pending?: boolean;
		onconfirm: (cleanOrdinals: number[]) => Promise<void> | void;
		onclose?: () => void;
	}

	let {
		open = $bindable(false),
		blockedBundles,
		cleanBundles,
		pending = false,
		onconfirm,
		onclose
	}: Props = $props();

	const title = $derived(
		`${blockedBundles.length} ${blockedBundles.length === 1 ? 'album was' : 'albums were'} changed outside DroppedNeedle`
	);

	async function confirmClean(): Promise<void> {
		if (!cleanBundles.length) return;
		await onconfirm(cleanBundles.map((bundle) => bundle.bundle_ordinal));
	}
</script>

<Modal
	bind:open
	size="sheet"
	{title}
	description="Albums with a file changed by another app are left as they are."
	icon={TriangleAlert}
	iconTone="warning"
	closeButton
	focusTitle
	dismissible={!pending}
	{onclose}
>
	<div class="space-y-5 p-4 md:p-6">
		<Card variant="bordered" padding="md" class="border-warning/40 bg-warning/5">
			<div class="flex items-center gap-2 text-sm font-semibold text-warning">
				<Shield class="size-4 shrink-0" aria-hidden="true" />
				<span>
					Changed outside - will stay as-is · {blockedBundles.length}
					{blockedBundles.length === 1 ? 'album' : 'albums'}
				</span>
			</div>
			<ul class="mt-3 divide-y divide-base-content/10">
				{#each blockedBundles as bundle (bundle.bundle_ordinal)}
					<li class="py-2.5 first:pt-0 last:pb-0">
						<p class="text-sm font-medium text-title">
							{bundle.album_title}{#if bundle.artist_name}
								<span class="font-normal text-muted"> · {bundle.artist_name}</span>
							{/if}
						</p>
						<p class="mt-0.5 text-xs text-muted">
							{bundle.reason_detail || 'Changed outside DroppedNeedle · Left as-is'}
						</p>
					</li>
				{/each}
			</ul>
		</Card>

		{#if cleanBundles.length > 0}
			<section class="space-y-2">
				<p class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
					Ready to undo · {cleanBundles.length}
					{cleanBundles.length === 1 ? 'album' : 'albums'}
				</p>
				<Card variant="bordered" padding="none">
					<ul class="divide-y divide-base-content/10">
						{#each cleanBundles as bundle (bundle.bundle_ordinal)}
							<li class="flex items-center justify-between gap-3 px-4 py-2.5 text-sm">
								<span class="flex min-w-0 items-center gap-2">
									<Check class="size-4 shrink-0 text-success" aria-hidden="true" />
									<span class="truncate">
										<strong>{bundle.album_title}</strong>
										{#if bundle.artist_name}
											<span class="text-muted"> · {bundle.artist_name}</span>
										{/if}
									</span>
								</span>
								<span class="shrink-0 text-xs text-muted">Will restore files and tags</span>
							</li>
						{/each}
					</ul>
				</Card>
			</section>
		{:else}
			<p class="text-sm text-muted">
				Every album in this run changed outside DroppedNeedle, so there are no clean albums left to
				undo.
			</p>
		{/if}
	</div>

	{#snippet actions()}
		<div class="flex w-full flex-wrap items-center justify-between gap-3">
			<span class="text-xs text-muted">
				{cleanBundles.length}
				{cleanBundles.length === 1 ? 'album' : 'albums'} will move back · {blockedBundles.length} left
				as-is
			</span>
			<div class="ml-auto flex gap-2">
				<Button variant="ghost" disabled={pending} onclick={() => (open = false)}>Cancel</Button>
				{#if cleanBundles.length > 0}
					<AsyncButton variant="warning" {pending} onclick={confirmClean}>
						Undo {cleanBundles.length} clean {cleanBundles.length === 1 ? 'album' : 'albums'}
					</AsyncButton>
				{/if}
			</div>
		</div>
	{/snippet}
</Modal>
