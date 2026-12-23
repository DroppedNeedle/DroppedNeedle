import type { HeldFile } from '$lib/features/downloads/queries/types';
import { formatAudioSpecs } from '$lib/utils/formatting';

/**
 * Compact audio summary for collapsed multi-file held cards:
 * - uniform format and specs across every file -> e.g. `FLAC 16-bit / 44.1 kHz`
 * - one format with varying or missing specs -> e.g. `FLAC`
 * - multiple formats -> `Mixed formats`
 * - no stored format on any file -> `null`
 */
export function summarizeHeldFilesAudio(files: readonly HeldFile[]): string | null {
	const formats = new Set<string>();
	for (const file of files) {
		const fmt = file.file_format?.trim().toUpperCase();
		if (fmt) formats.add(fmt);
	}
	if (formats.size === 0) return null;
	if (formats.size > 1) return 'Mixed formats';

	const [format] = formats;
	let sharedSpec: string | null = null;
	for (const file of files) {
		if (!file.file_format?.trim()) return format;
		const spec = formatAudioSpecs({
			format: file.file_format,
			bit_depth: file.bit_depth,
			sample_rate: file.sample_rate,
			bit_rate: file.bit_rate
		});
		if (!spec) return format;
		if (sharedSpec === null) {
			sharedSpec = spec;
		} else if (sharedSpec !== spec) {
			return format;
		}
	}
	return sharedSpec ? `${format} ${sharedSpec}` : format;
}
