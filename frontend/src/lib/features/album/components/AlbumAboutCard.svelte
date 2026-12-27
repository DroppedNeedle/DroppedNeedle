<script lang="ts">
	import { readonlySet } from '$lib/utils/collections';
	import { ChevronDown, ChevronUp, ExternalLink } from 'lucide-svelte';
	import type { AlbumAboutResponse } from '$lib/features/album/queries/types';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
	import { withBasePath } from '$lib/utils/basePath';

	interface Props {
		about: AlbumAboutResponse | null | undefined;
		loading?: boolean;
	}

	let { about, loading = false }: Props = $props();

	const headingId = $props.id();
	const summary = $derived(about?.summary?.trim() ?? '');
	const sourceLink = $derived(outsideLink(about?.source_url));
	const tags = $derived.by(() => {
		const seen = readonlySet<string>();
		const unique: string[] = [];
		for (const raw of about?.tags ?? []) {
			const tag = raw.trim();
			if (!tag) continue;
			const key = tag.toLowerCase();
			if (seen.has(key)) continue;
			seen.add(key);
			unique.push(tag);
			if (unique.length >= 10) break;
		}
		return unique;
	});
	const hasSummary = $derived(summary.length > 0);
	const hasTags = $derived(tags.length > 0);
	const hasContent = $derived(hasSummary || hasTags);

	let textExpanded = $state(false);
	let textElement: HTMLElement | undefined = $state();
	let showReadMore = $state(false);

	function checkTextHeight() {
		if (!textElement || textExpanded) return;
		const lineHeight = parseFloat(getComputedStyle(textElement).lineHeight);
		const actualHeight = textElement.scrollHeight;
		showReadMore =
			Number.isFinite(lineHeight) && lineHeight > 0
				? actualHeight > lineHeight * 4 + 1
				: actualHeight > textElement.clientHeight + 1;
	}

	$effect(() => {
		// Reset expansion when switching albums and re-measure once laid out.
		if (!summary) {
			textExpanded = false;
			showReadMore = false;
			return;
		}
		textExpanded = false;
		const timer = setTimeout(() => checkTextHeight(), 50);
		return () => clearTimeout(timer);
	});
</script>

{#if loading}
	<Card>
		<div class="mb-3 flex items-center gap-2">
			<div class="skeleton h-5 w-16"></div>
		</div>
		<div class="skeleton h-4 w-full"></div>
		<div class="skeleton h-4 w-full"></div>
		<div class="skeleton h-4 w-3/4"></div>
		<div class="mt-3 flex gap-2">
			<div class="skeleton h-6 w-16 rounded-full"></div>
			<div class="skeleton h-6 w-20 rounded-full"></div>
			<div class="skeleton h-6 w-14 rounded-full"></div>
		</div>
	</Card>
{:else if hasContent}
	<Card as="section" aria-labelledby={headingId}>
		<div class="flex items-center justify-between gap-2">
			<h3 id={headingId} class="text-sm font-semibold">About</h3>
			{#if sourceLink}
				<Button
					variant="ghost"
					size="xs"
					icon={ExternalLink}
					href={sourceLink}
					target="_blank"
					rel="noopener noreferrer"
				>
					Wikipedia
				</Button>
			{/if}
		</div>

		{#if hasSummary}
			<div class="text-sm leading-relaxed text-base-content/80 sm:text-base">
				{#if textExpanded}
					<div>{summary}</div>
					<Button
						variant="ghost"
						size="sm"
						icon={ChevronUp}
						iconPosition="end"
						class="mt-2"
						onclick={() => (textExpanded = false)}
					>
						Show less
					</Button>
				{:else}
					<div bind:this={textElement} class="line-clamp-4 overflow-hidden">
						{summary}
					</div>
					{#if showReadMore}
						<Button
							variant="ghost"
							size="sm"
							icon={ChevronDown}
							iconPosition="end"
							class="mt-2"
							onclick={() => (textExpanded = true)}
						>
							Read more
						</Button>
					{/if}
				{/if}
			</div>
		{/if}

		{#if hasTags}
			<div class="flex flex-wrap gap-2">
				{#each tags as tag (tag)}
					<a
						href={withBasePath(`/genre?name=${encodeURIComponent(tag)}`)}
						class="badge badge-outline badge-sm cursor-pointer transition-colors hover:badge-primary"
					>
						{tag}
					</a>
				{/each}
			</div>
		{/if}
	</Card>
{/if}
