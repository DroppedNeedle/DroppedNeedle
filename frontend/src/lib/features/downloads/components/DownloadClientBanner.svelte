<!--
	Blocking download-client issues at the top of the Downloads queue. An
	admin sees one row per client issue with its Fix link; everyone else
	sees only when every enabled source is blocked.
-->
<script lang="ts">
	import { TriangleAlert } from 'lucide-svelte';

	import type { components } from '$lib/api/v3/openapi';
	import { describeDownloadClientIssue } from '$lib/features/health/components/problemText';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	type DownloadClientIssue = components['schemas']['DownloadClientIssue'];

	interface Props {
		/** Blocking client issues, admin only. */
		issues: DownloadClientIssue[];
		/** True when every enabled download source is blocked. */
		paused: boolean;
	}

	let { issues, paused }: Props = $props();
</script>

{#if issues.length > 0}
	<Card variant="note" tone="warning" padding="sm" role="status">
		<ul class="divide-y divide-line">
			{#each issues as issue (issue.client + ':' + issue.kind)}
				{@const view = describeDownloadClientIssue(issue)}
				<li class="flex flex-wrap items-center gap-x-3 gap-y-2 py-2 first:pt-0 last:pb-0">
					<TriangleAlert class="size-5 shrink-0 text-warning" aria-hidden="true" />
					<span class="min-w-0 flex-1 basis-56 text-sm">{view.sentence}</span>
					{#if view.fixHref}
						<Button
							variant="outline"
							size="xs"
							href={withBasePath(view.fixHref)}
							class="max-sm:min-h-11"
						>
							Fix
						</Button>
					{/if}
				</li>
			{/each}
		</ul>
	</Card>
{:else if paused}
	<Card variant="note" tone="warning" padding="sm" role="status">
		<div class="flex items-center gap-3">
			<TriangleAlert class="size-5 shrink-0 text-warning" aria-hidden="true" />
			<p class="min-w-0 flex-1 text-sm">
				Downloads are paused - a download source needs your admin's attention.
			</p>
		</div>
	</Card>
{/if}
