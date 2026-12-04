<!--
	A share link just made, with Share and Copy. A phone opens its share
	sheet and copies only from a tap, and the tap that made the link was
	spent waiting for the server, so these buttons give it a fresh one.
-->
<script lang="ts">
	import { Check, Copy, Share2 } from 'lucide-svelte';
	import {
		copyLink,
		formatShareDate,
		hasShareSheet,
		sendLink,
		type ShareLink
	} from '$lib/features/profile/queries/shares.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';

	let { link }: { link: ShareLink } = $props();

	const ready = $derived(link.ready);
	const sheet = hasShareSheet();
	let copied = $state(false);

	$effect(() => {
		void ready;
		copied = false;
	});

	async function handleCopy() {
		if (!ready) return;
		if (await copyLink(ready.url, { silent: true })) {
			copied = true;
		}
	}
</script>

<Modal
	bind:open={
		() => ready !== null,
		(open) => {
			if (!open) link.dismiss();
		}
	}
	title="Share link"
	description={ready
		? `${ready.title || 'Shared songs'} · Anyone can play it until ${formatShareDate(ready.expiresAt)}`
		: undefined}
	size="sm"
	focusTitle
>
	<div class="flex flex-col gap-2 sm:flex-row sm:items-stretch">
		<code
			class="min-w-0 flex-1 break-all select-all rounded-field border border-line bg-base-100 px-3 py-2 font-mono text-xs"
		>
			{ready?.url ?? ''}
		</code>
		<Button
			size="sm"
			variant={sheet ? 'outline' : 'primary'}
			icon={copied ? Check : Copy}
			onclick={handleCopy}
		>
			{copied ? 'Copied' : 'Copy'}
		</Button>
	</div>
	{#snippet actions()}
		<Button variant="ghost" onclick={() => link.dismiss()}>Done</Button>
		{#if sheet}
			<Button
				variant="primary"
				icon={Share2}
				onclick={() => ready && void sendLink(ready.url, ready.title)}
			>
				Share
			</Button>
		{/if}
	{/snippet}
</Modal>
