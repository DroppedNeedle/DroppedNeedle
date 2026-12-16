<script lang="ts">
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import '$lib/shell/release-notes.css';
	import { goto } from '$app/navigation';
	import { dismissWhatsNew } from '$lib/stores/version.svelte';
	import SafeHtml from '$lib/ui/SafeHtml.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import { Sparkles, ExternalLink } from 'lucide-svelte';
	import type { GitHubRelease } from '$lib/shell/version.svelte';

	interface Props {
		currentVersion: string | null;
		releases: GitHubRelease[];
		/** The release these notes are for; closing marks it seen. */
		dismissKey: string;
	}
	let { currentVersion, releases, dismissKey }: Props = $props();

	// Mounted only when there are notes for a release not yet seen.
	let open = $state(true);

	const sections = $derived(
		releases.flatMap((r) =>
			r.body && r.body.trim() ? [{ tag: r.tag_name, name: r.name ?? null, body: r.body }] : []
		)
	);

	// However it closes, this release has been seen.
	function dismiss() {
		dismissWhatsNew(dismissKey);
	}

	function close() {
		dismiss();
		open = false;
	}

	function handleViewChangelog() {
		close();
		goto(settingsHref('version'));
	}
</script>

<Modal
	bind:open
	title="What's New"
	description={currentVersion ?? undefined}
	icon={Sparkles}
	size="lg"
	closeButton
	onclose={dismiss}
>
	{#if sections.length > 0}
		<div
			class="whats-new-content release-notes-prose max-h-[55vh] overflow-y-auto rounded-lg border border-line bg-base-100 p-4"
		>
			{#each sections as section, i (section.tag)}
				{#if i > 0}
					<div class="divider my-4 opacity-20"></div>
				{/if}
				<p class="mb-3 border-b border-line pb-2 text-sm font-semibold text-base-content">
					{section.name ?? section.tag}
				</p>
				<SafeHtml markdown={section.body} class="prose prose-sm max-w-none text-base-content/75" />
			{/each}
		</div>
	{/if}

	{#snippet actions()}
		<Button
			variant="ghost"
			size="sm"
			icon={ExternalLink}
			iconPosition="end"
			onclick={handleViewChangelog}
		>
			View full changelog
		</Button>
		<Button variant="accent" size="sm" onclick={close}>Got it</Button>
	{/snippet}
</Modal>

<style>
	.whats-new-content {
		scrollbar-width: thin;
		scrollbar-color: oklch(from var(--color-accent) l c h / 0.15) transparent;
	}
</style>
