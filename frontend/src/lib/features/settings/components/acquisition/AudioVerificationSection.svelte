<!--
	Opt-in audio verification controls inside Settings > Quality and upgrades.
	All three guards default to Off and act independently on incoming downloads
	and automatic upgrades; manual human overrides always bypass them.
-->
<script lang="ts">
	import type { components } from '$lib/api/v3/openapi';
	import NumberField from '$lib/ui/NumberField.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';

	type ForensicGateMode = components['schemas']['ForensicGateMode'];

	interface Props {
		transcodeCheck: ForensicGateMode;
		flacMd5Check: ForensicGateMode;
		protectDynamicRange: ForensicGateMode;
		dynamicRangeDropThreshold: number;
		fieldError: (field: string, label: string) => string | null;
	}

	let {
		transcodeCheck = $bindable(),
		flacMd5Check = $bindable(),
		protectDynamicRange = $bindable(),
		dynamicRangeDropThreshold = $bindable(),
		fieldError
	}: Props = $props();

	const MODE_OPTIONS: { value: ForensicGateMode; label: string }[] = [
		{ value: 'off', label: 'Off' },
		{ value: 'hold', label: 'Hold' },
		{ value: 'reject', label: 'Reject' }
	];
</script>

<div class="flex flex-col gap-4">
	<p class="text-xs text-muted">
		Independent checks on incoming downloads and automatic upgrades. Hold sends flagged releases to
		Downloads &gt; To decide for manual review; Reject discards them automatically and tries the
		next release. Manual picks and overrides from Held always bypass Reject.
	</p>

	<div class="flex flex-col divide-y divide-line rounded-field border border-line bg-base-100">
		<div class="flex flex-col gap-3 p-3.5 sm:flex-row sm:items-start sm:justify-between">
			<div class="min-w-0 flex-1 space-y-0.5">
				<p class="text-sm font-semibold">Fake-FLAC / transcode check</p>
				<p class="text-xs text-muted">
					Catches 128k/192k MP3 transcodes packed into lossless containers and abstains on dark or
					acoustic recordings. Upsampled hi-res files are flagged as informational in Audio Health
					rather than auto-rejected.
				</p>
				{#if fieldError('lossless_transcode_check', 'Fake-FLAC / transcode check')}
					<p class="text-xs text-error" role="alert">
						{fieldError('lossless_transcode_check', 'Fake-FLAC / transcode check')}
					</p>
				{/if}
			</div>
			<div class="shrink-0">
				<SegmentedChoice
					options={MODE_OPTIONS}
					bind:value={transcodeCheck}
					label="Fake-FLAC / transcode check"
					size="sm"
				/>
			</div>
		</div>

		<div class="flex flex-col gap-3 p-3.5 sm:flex-row sm:items-start sm:justify-between">
			<div class="min-w-0 flex-1 space-y-0.5">
				<p class="text-sm font-semibold">Corrupt FLAC checksum (MD5)</p>
				<p class="text-xs text-muted">
					Verifies decoded audio against the FLAC STREAMINFO MD5 hash before placing into your
					library.
				</p>
				{#if fieldError('flac_md5_check', 'Corrupt FLAC checksum (MD5)')}
					<p class="text-xs text-error" role="alert">
						{fieldError('flac_md5_check', 'Corrupt FLAC checksum (MD5)')}
					</p>
				{/if}
			</div>
			<div class="shrink-0">
				<SegmentedChoice
					options={MODE_OPTIONS}
					bind:value={flacMd5Check}
					label="Corrupt FLAC checksum (MD5)"
					size="sm"
				/>
			</div>
		</div>

		<div class="flex flex-col gap-3 p-3.5">
			<div class="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
				<div class="min-w-0 flex-1 space-y-0.5">
					<p class="text-sm font-semibold">Protect dynamic range on upgrades</p>
					<p class="text-xs text-muted">
						Stops a heavily compressed remaster from silently replacing a more dynamic copy you
						already own (album median with a per-track backstop).
					</p>
					{#if fieldError('protect_dynamic_range', 'Protect dynamic range on upgrades')}
						<p class="text-xs text-error" role="alert">
							{fieldError('protect_dynamic_range', 'Protect dynamic range on upgrades')}
						</p>
					{/if}
				</div>
				<div class="shrink-0">
					<SegmentedChoice
						options={MODE_OPTIONS}
						bind:value={protectDynamicRange}
						label="Protect dynamic range on upgrades"
						size="sm"
					/>
				</div>
			</div>

			{#if protectDynamicRange !== 'off'}
				<div class="max-w-xs">
					<NumberField
						label="Max allowed drop"
						unit="DR"
						help="Flag upgrades whose dynamic range drops by at least this many DR points (1 to 10)."
						size="sm"
						bind:value={dynamicRangeDropThreshold}
						min={1}
						max={10}
						error={fieldError('dynamic_range_drop_threshold', 'Max allowed drop')}
					/>
				</div>
			{/if}
		</div>
	</div>
</div>
