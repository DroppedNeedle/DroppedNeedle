<script lang="ts" module>
	import type { CandidateRefusal } from '$lib/features/downloads/queries/SearchQueries.svelte';

	/** Why an automatic pick never takes a candidate, as a short label. */
	export const REFUSAL_LABELS: Record<CandidateRefusal, string> = {
		quality_outside_range: 'Not in your quality settings',
		over_size_cap: 'Over your size limit',
		too_large_for_album: 'Too large for this album',
		ignored_term: 'Has a term you ignore',
		required_term_missing: 'Missing a term you require',
		below_minimum_score: 'Scored below your minimum'
	};
</script>

<script lang="ts">
	import { formatBytes } from '$lib/utils/formatting';
	import { AudioLines, CircleAlert, Disc3, Download, Puzzle } from 'lucide-svelte';

	import type { SearchCandidate } from '$lib/features/downloads/queries/SearchQueries.svelte';
	import Button from '$lib/ui/Button.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { formatSourceName } from './sourceName';

	interface Props {
		candidate: SearchCandidate;
		/** Only the single top recommended candidate uses the acid primary fill. */
		isTopRecommended?: boolean;
		onPick?: () => void;
		picking?: boolean;
		/** lock every pick button once a pick is in flight or committed (double-pick guard) */
		disabled?: boolean;
	}
	const {
		candidate,
		isTopRecommended = false,
		onPick,
		picking = false,
		disabled = false
	}: Props = $props();

	const isSoulseek = $derived(candidate.source === 'soulseek');
	const isUsenet = $derived(candidate.source === 'usenet');
	const isDeezer = $derived(candidate.source === 'deezer');
	const recommended = $derived(candidate.tier === 'recommended');
	const refusal = $derived(candidate.refusal?.[0] ?? null);
	const noteTone = $derived(
		candidate.note.code === 'minor_length_drift'
			? 'text-muted'
			: recommended
				? 'text-success'
				: refusal
					? 'text-muted'
					: 'text-warning'
	);
	const isLossless = $derived(
		Boolean(candidate.format && /\b(flac|alac|wav|aiff|ape|wv|dsd|pcm)\b/i.test(candidate.format))
	);
	const formatTone = $derived<'success' | 'error' | 'neutral'>(
		refusal === 'quality_outside_range' ? 'error' : isLossless ? 'success' : 'neutral'
	);
	const scoreLabel = $derived(
		candidate.score != null ? `score ${Math.round(candidate.score * 100)}%` : null
	);
	const lengthsLabel = $derived(
		candidate.length_misses
			? `${candidate.length_misses} ${candidate.length_misses === 1 ? 'length' : 'lengths'} off`
			: null
	);

	const ageLabel = $derived.by(() => {
		if (!candidate.posted_at) return '';
		const days = Math.floor((Date.now() / 1000 - candidate.posted_at) / 86400);
		if (days <= 0) return 'today';
		return days >= 30 ? `${Math.floor(days / 30)}mo` : `${days}d`;
	});

	const tracksLabel = $derived(
		candidate.tracks_matched != null && candidate.tracks_total != null
			? `${candidate.tracks_matched}/${candidate.tracks_total} tracks`
			: candidate.file_count > 0
				? `${candidate.file_count} ${candidate.file_count === 1 ? 'file' : 'files'}`
				: null
	);
	const speedLabel = $derived.by(() => {
		if (!candidate.upload_speed) return null;
		if (candidate.upload_speed >= 1_000_000) {
			return `${(candidate.upload_speed / 1_000_000).toFixed(1)} MB/s`;
		}
		return `${Math.round(candidate.upload_speed / 1000)} KB/s`;
	});
	const subtitle = $derived(
		isUsenet
			? (candidate.indexer ?? formatSourceName(candidate.source))
			: isDeezer
				? formatSourceName(candidate.source)
				: (candidate.username ?? formatSourceName(candidate.source))
	);
	const fileList = $derived(
		candidate.files
			.slice(0, 20)
			.map((file) => file.filename.split(/[\\/]/).pop())
			.join('\n')
	);

	interface MetaItem {
		key: string;
		text: string;
		title?: string;
		className?: string;
	}

	const metaItems = $derived.by((): MetaItem[] => {
		const items: MetaItem[] = [];
		if (scoreLabel) {
			items.push({
				key: 'score',
				text: scoreLabel,
				title: "The source's own match score for this release"
			});
		}
		if (tracksLabel) {
			items.push({ key: 'tracks', text: tracksLabel, title: fileList || undefined });
		}
		if (lengthsLabel) {
			items.push({ key: 'lengths', text: lengthsLabel, className: 'text-warning' });
		}
		if (candidate.size_bytes > 0) {
			items.push({ key: 'size', text: formatBytes(candidate.size_bytes) });
		}
		if (isUsenet) {
			if (candidate.grabs) {
				items.push({
					key: 'grabs',
					text: `${candidate.grabs.toLocaleString()} ${candidate.grabs === 1 ? 'grab' : 'grabs'}`
				});
			}
			if (ageLabel) items.push({ key: 'age', text: ageLabel });
		}
		if (isSoulseek) {
			if (speedLabel) items.push({ key: 'speed', text: speedLabel });
			if (candidate.has_free_slot) {
				items.push({ key: 'slot', text: 'free slot', className: 'text-success' });
			} else if (candidate.queue_length) {
				items.push({ key: 'queue', text: `${candidate.queue_length} queued` });
			}
		}
		return items;
	});
</script>

<article
	class="flex items-start gap-3 px-3.5 py-3 transition-colors hover:bg-base-300 motion-reduce:transition-none sm:items-center sm:gap-4"
>
	<div
		class="hidden size-12 shrink-0 place-items-center rounded-field border border-line bg-base-200 sm:grid"
		aria-hidden="true"
	>
		{#if isSoulseek}
			<Disc3 class="size-6 text-muted" />
		{:else if isUsenet}
			<Download class="size-6 text-muted" />
		{:else if isDeezer}
			<AudioLines class="size-6 text-muted" />
		{:else}
			<Puzzle class="size-6 text-muted" />
		{/if}
	</div>

	<div class="min-w-0 flex-1">
		<p class="truncate text-base font-semibold" title={candidate.title}>{candidate.title}</p>
		<p class="truncate text-sm text-muted" title={subtitle}>{subtitle}</p>
		{#if refusal}
			<p
				class="mt-1 flex items-center gap-1 text-xs font-medium text-error"
				data-testid="candidate-refusal"
			>
				<CircleAlert class="size-3.5 shrink-0" aria-hidden="true" />
				{REFUSAL_LABELS[refusal]}
			</p>
		{/if}
		<p class="mt-1 text-xs {noteTone}" data-testid="candidate-note">
			{candidate.note.text}
		</p>
		{#if candidate.format || metaItems.length > 0}
			<div class="mt-1.5 flex flex-wrap items-center gap-x-2 gap-y-1">
				{#if candidate.format}
					<StatusChip tone={formatTone} size="xs">{candidate.format}</StatusChip>
				{/if}
				{#if metaItems.length > 0}
					<p class="font-mono text-xs tabular-nums text-muted">
						{#each metaItems as item, idx (item.key)}
							{#if idx > 0}<span aria-hidden="true">&nbsp;·&nbsp;</span>{/if}<span
								class={item.className}
								title={item.title}
							>
								{item.text}
							</span>
						{/each}
					</p>
				{/if}
			</div>
		{/if}
	</div>

	<Button
		variant={isTopRecommended ? 'primary' : 'outline'}
		size="sm"
		class="min-h-11 shrink-0"
		loading={picking}
		{disabled}
		onclick={onPick}
		aria-label={`Pick ${candidate.title} from ${subtitle}`}
	>
		{recommended ? 'Pick' : refusal ? 'Pick anyway…' : 'Pick anyway'}
	</Button>
</article>
