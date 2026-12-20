<!--
	Plain-language report for a Navidrome `.nsp` import: how many rules were
	kept, which way the result may differ, and a disclosure with every
	dropped, approximated or ignored rule and setting. Text only, no HTML.
-->
<script lang="ts">
	import Card from '$lib/ui/Card.svelte';
	import type { NspImport, NspReason } from '../queries/smart.svelte';

	const DIRECTION_TEXT: Record<NspImport['direction'], string> = {
		exact: 'Same songs as in Navidrome.',
		wider: 'May include more songs than in Navidrome.',
		narrower: 'May include fewer songs than in Navidrome.',
		mixed: 'May include different songs than in Navidrome.'
	};

	const OUTCOME_LABELS: Record<NspImport['notes'][number]['outcome'], string> = {
		dropped: 'Skipped',
		approximated: 'Approximated',
		ignored: 'Ignored'
	};

	const NOTE_REASON_LABELS: Record<NspReason, string> = {
		unknown_field: 'Field not supported',
		unsupported_operator: 'Operator not supported',
		invalid_value: 'Invalid value',
		fixed_date: 'Fixed date not supported',
		artist_not_found: 'Artist not found',
		artist_ambiguous: 'Artist matches several',
		playlist_reference: 'Playlist reference not supported',
		too_deep: 'Nested too deep',
		too_many_rules: 'Over 16 rules',
		format_approximated: 'Format approximated',
		sort_not_supported: 'Sort not supported',
		sort_keys_dropped: 'Extra sort keys dropped',
		sort_approximated: 'Sort approximated',
		limit_clamped: 'Limit clamped',
		limit_percent: 'Limit percent not supported',
		other_root_list: 'Other root list ignored',
		matches_everything: 'Matches everything',
		unused_setting: 'Setting unused'
	};

	interface Props {
		report: NspImport;
		/** Shown in the nothing-could-be-used dialog. */
		refused?: boolean;
	}

	let { report, refused = false }: Props = $props();
</script>

<Card
	variant="note"
	tone={report.direction === 'exact' && report.notes.length === 0 ? 'default' : 'warning'}
	padding="sm"
	class="space-y-1.5"
>
	<p class="text-sm font-medium">
		{#if refused}
			No rules were kept.
		{:else}
			Kept {report.kept} of {report.total}
			{report.total === 1 ? 'rule' : 'rules'}. {DIRECTION_TEXT[report.direction]}
		{/if}
	</p>
	{#if report.notes.length > 0}
		<details class="text-xs" open={refused}>
			<summary class="cursor-pointer font-medium text-warning">
				What changed during import ({report.notes.length})
			</summary>
			<ul class="mt-1.5 space-y-1">
				{#each report.notes as note, index (index)}
					<li class="flex flex-wrap items-baseline gap-x-1.5">
						<span class="font-semibold">{OUTCOME_LABELS[note.outcome]}:</span>
						<span class="font-mono break-all">{note.source}</span>
						<span class="text-muted">
							{NOTE_REASON_LABELS[note.reason]} ({note.effect})
						</span>
					</li>
				{/each}
			</ul>
		</details>
	{/if}
</Card>
