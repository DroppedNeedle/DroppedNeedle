<script lang="ts">
	import { Check, TriangleAlert } from 'lucide-svelte';

	import { formatCountdown } from '$lib/features/downloads/queries/downloadStatus';
	import type { HeldEntry, HeldFile } from '$lib/features/downloads/queries/types';
	import LibraryFormatBadge from '$lib/features/library/components/LibraryFormatBadge.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import { formatAudioSpecs } from '$lib/utils/formatting';

	import HeldFileRow from './HeldFileRow.svelte';

	interface Props {
		entry: HeldEntry;
		files: HeldFile[];
		/** Suppress primary button fill on embedded file rows when the card header owns the primary CTA. */
		suppressRowPrimary?: boolean;
		/** Render embedded per-file controls below each comparison row (disable on single-file cards). */
		showRowControls?: boolean;
	}

	let { entry, files, suppressRowPrimary = false, showRowControls = true }: Props = $props();

	const SOURCE_LABELS: Record<string, string> = {
		soulseek: 'Soulseek',
		usenet: 'Usenet',
		deezer: 'Deezer',
		upload: 'Upload',
		import_folder: 'Import folder'
	};

	function sourceLabel(source: string): string {
		if (source in SOURCE_LABELS) return SOURCE_LABELS[source];
		if (source.startsWith('plugin:')) return source.slice('plugin:'.length) || 'Plugin';
		return source;
	}

	function fmtSeconds(seconds: number): string {
		return formatCountdown(Number.isFinite(seconds) ? seconds : 0);
	}

	function durationDrift(file: HeldFile): { delta: number; label: string } | null {
		if (file.duration_seconds == null || file.expected_duration_seconds == null) return null;
		const delta = Math.round(file.duration_seconds - file.expected_duration_seconds);
		if (Math.abs(delta) <= 3) return null;
		const abs = Math.abs(delta);
		const sign = delta > 0 ? '+' : '-';
		if (abs >= 60) {
			const mins = Math.floor(abs / 60);
			const secs = abs % 60;
			return { delta, label: `${sign}${mins}m ${secs}s drift` };
		}
		return { delta, label: `${sign}${abs}s drift` };
	}

	function isMismatchFile(file: HeldFile): boolean {
		return (
			file.reason === 'fingerprint_mismatch' ||
			file.reason === 'fingerprint_unconfirmed' ||
			file.reason === 'tag_mismatch' ||
			file.reason === 'suspect_transcode' ||
			file.reason === 'lower_dynamic_range' ||
			(file.reason === 'corrupt' && file.forensic_md5_mismatch === true) ||
			durationDrift(file) !== null
		);
	}

	function verificationLine(file: HeldFile): { text: string; warn: boolean } | null {
		const heard = file.evidence_title?.trim();
		const artist = file.evidence_artist?.trim();
		const by = artist ? ` by ${artist}` : '';

		if (
			(file.reason === 'fingerprint_mismatch' || file.reason === 'fingerprint_unconfirmed') &&
			file.evidence_score != null
		) {
			const pct = Math.round(file.evidence_score * 100);
			const text = heard
				? `AcoustID heard "${heard}"${by} (${pct}%)`
				: `AcoustID heard a different recording${by} (${pct}%)`;
			return { text, warn: true };
		}
		if (file.reason === 'fingerprint_unconfirmed' && file.evidence_score == null) {
			const detail = file.reason_detail?.trim().replace(/\.+$/, '');
			if (detail) return { text: detail, warn: true };
		}
		if (file.reason === 'tag_mismatch' && (heard || artist)) {
			return { text: `File tags say "${heard ?? 'unknown'}"${by}`, warn: true };
		}
		if (file.reason === 'target_occupied') {
			const detail = file.reason_detail?.trim().replace(/\.+$/, '');
			return detail ? { text: `Existing file: ${detail}`, warn: false } : null;
		}
		if (file.reason === 'tags_unsupported') {
			const detail = file.reason_detail?.trim().replace(/\.+$/, '');
			return detail ? { text: detail, warn: true } : null;
		}
		if (file.reason === 'suspect_transcode') {
			const cutoff =
				file.forensic_cutoff_hz != null
					? `${(file.forensic_cutoff_hz / 1000).toFixed(1)} kHz cliff`
					: 'sharp high-frequency cutoff';
			return { text: `Suspect transcode (${cutoff})`, warn: true };
		}
		if (file.reason === 'lower_dynamic_range') {
			const cur =
				file.forensic_existing_dr_score != null
					? `DR${Math.round(file.forensic_existing_dr_score)}`
					: null;
			const inc = file.forensic_dr_score != null ? `DR${Math.round(file.forensic_dr_score)}` : null;
			return {
				text: cur && inc ? `Lower dynamic range (${cur} -> ${inc})` : 'Lower dynamic range',
				warn: true
			};
		}
		if (file.reason === 'corrupt' && file.forensic_md5_mismatch === true) {
			return { text: 'FLAC STREAMINFO MD5 mismatch', warn: true };
		}
		return null;
	}

	function expectedLabel(file: HeldFile): string | null {
		if (!file.track_title) return null;
		const discPrefix =
			file.disc_number != null && file.disc_number > 1 ? `Disc ${file.disc_number} · ` : '';
		const trackPrefix = file.track_number ? `${file.track_number}. ` : '';
		return `${discPrefix}${trackPrefix}${file.track_title}`;
	}

	const mismatchCount = $derived(files.filter(isMismatchFile).length);
	const summaryText = $derived.by(() => {
		const countPart = `${files.length} ${files.length === 1 ? 'file' : 'files'}`;
		if (mismatchCount > 0) {
			return `${countPart} · ${mismatchCount} ${mismatchCount === 1 ? 'mismatch' : 'mismatches'}`;
		}
		return countPart;
	});
</script>

<PaperPanel class="mt-3">
	{#snippet head()}
		<div class="flex flex-wrap items-center justify-between gap-2 px-3 py-2 sm:px-4">
			<span class="font-mono text-xs font-semibold tracking-wide text-paper-content uppercase">
				Track-match receipt
			</span>
			<span class="font-mono text-xs text-muted tabular-nums">
				{summaryText}
			</span>
		</div>
	{/snippet}

	<ul class="divide-y divide-paper-border">
		{#each files as file (file.id)}
			{@const drift = durationDrift(file)}
			{@const verify = verificationLine(file)}
			{@const expected = expectedLabel(file)}
			{@const specs = formatAudioSpecs({
				format: file.file_format,
				bit_depth: file.bit_depth,
				sample_rate: file.sample_rate,
				bit_rate: file.bit_rate
			})}
			{@const cleanFit = !isMismatchFile(file) && expected !== null}
			<li class="space-y-3 p-3 sm:p-4">
				<div class="grid grid-cols-1 gap-3 md:grid-cols-2 sm:gap-4">
					<!-- Incoming file -->
					<div class="min-w-0 space-y-1">
						<p class="font-mono text-xs tracking-wide text-muted uppercase">Incoming file</p>
						<p
							class="text-sm font-semibold break-words text-paper-content"
							title={file.original_name}
						>
							{file.display_name || file.original_name}
						</p>
						<div class="flex flex-wrap items-center gap-1.5 text-xs text-muted">
							{#if file.duration_seconds != null}
								<span class="font-mono text-paper-content tabular-nums">
									{fmtSeconds(file.duration_seconds)}
								</span>
							{/if}
							{#if file.file_format}
								<LibraryFormatBadge format={file.file_format} size="badge-xs" />
							{/if}
							{#if specs}
								<span class="font-mono whitespace-nowrap tabular-nums">{specs}</span>
							{/if}
							<span class="dn-receipt-pill font-mono text-xs">
								{sourceLabel(file.source)}
							</span>
						</div>
					</div>

					<!-- Expected track & verification -->
					<div class="min-w-0 space-y-1">
						<p class="font-mono text-xs tracking-wide text-muted uppercase">Expected track</p>
						{#if expected}
							<div class="flex flex-wrap items-center gap-1.5">
								{#if cleanFit}
									<Check class="size-3.5 shrink-0 text-success" aria-hidden="true" />
								{:else if isMismatchFile(file)}
									<TriangleAlert class="size-3.5 shrink-0 text-paper-warning" aria-hidden="true" />
								{/if}
								<p class="min-w-0 text-sm font-semibold break-words text-paper-content">
									{expected}
								</p>
							</div>
						{:else}
							<p class="text-sm text-muted">Unpaired - pick an album with Match</p>
						{/if}

						{#if file.expected_duration_seconds != null || drift}
							<div class="flex flex-wrap items-center gap-1.5 text-xs">
								{#if file.expected_duration_seconds != null}
									<span class="font-mono text-muted tabular-nums">
										Expected {fmtSeconds(file.expected_duration_seconds)}
									</span>
								{/if}
								{#if drift}
									<span
										class="dn-receipt-pill dn-receipt-pill--warn font-mono text-xs tabular-nums"
									>
										{drift.label}
									</span>
								{/if}
							</div>
						{/if}

						{#if verify}
							<p
								class="flex items-start gap-1.5 text-xs break-words {verify.warn
									? 'font-medium text-paper-warning'
									: 'text-muted'}"
							>
								{#if verify.warn}
									<TriangleAlert
										class="mt-0.5 size-3.5 shrink-0 text-paper-warning"
										aria-hidden="true"
									/>
								{/if}
								<span>{verify.text}</span>
							</p>
						{/if}
					</div>
				</div>

				{#if showRowControls}
					<div class="border-t border-paper-border pt-2.5">
						<HeldFileRow
							{entry}
							{file}
							showTitle={false}
							suppressPrimary={suppressRowPrimary}
							embeddedInPaper
						/>
					</div>
				{/if}
			</li>
		{/each}
	</ul>
</PaperPanel>

<style>
	.dn-receipt-pill {
		display: inline-flex;
		align-items: center;
		padding: 0.125rem 0.5rem;
		border: 1px solid var(--dn-paper-border);
		border-radius: 9999px;
		color: var(--dn-paper-content);
		line-height: 1.25;
	}

	.dn-receipt-pill--warn {
		border-color: var(--dn-paper-warning);
		color: var(--dn-paper-warning);
		font-weight: 600;
	}
</style>
