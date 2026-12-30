import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';

import type { HeldEntry, HeldFile } from '$lib/features/downloads/queries/types';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import HeldFileRow from './HeldFileRow.svelte';

function makeProfileBands(cutoffBand = 48): number[] {
	return Array.from({ length: 68 }, (_, i) => (i < cutoffBand ? 210 : 14));
}

function makeFile(overrides: Partial<HeldFile> = {}): HeldFile {
	return {
		id: 11,
		created_at: 1_700_000_000,
		original_name: '02 - Archangel.flac',
		display_name: '02 - Archangel.flac',
		source: 'soulseek',
		reason: 'suspect_transcode',
		reason_kind: 'hold',
		reason_text: 'Lossless file shows a sharp high-frequency cutoff.',
		reason_action: 'Listen below or use anyway to import.',
		actions: ['import'],
		file_format: 'flac',
		bit_depth: 16,
		sample_rate: 44100,
		bit_rate: 890,
		duration_seconds: 238,
		track_number: 2,
		track_title: 'Archangel',
		forensic_cutoff_hz: 16100,
		forensic_confidence: 0.82,
		forensic_spectral_profile: makeProfileBands(50),
		...overrides
	};
}

function makeEntry(file: HeldFile): HeldEntry {
	return {
		id: 7,
		origin: 'download',
		state: 'held',
		artist_name: 'Burial',
		album_title: 'Untrue',
		created_at: 1_700_000_000,
		expires_at: 1_707_776_000,
		is_loose_unit: false,
		bulk_importable: false,
		files: [file]
	};
}

describe('HeldFileRow forensic slips', () => {
	it('renders the suspect_transcode cutoff slip with spectral plot and wires Use anyway / Discard', async () => {
		const file = makeFile();
		const api = fakeApi({
			'POST /api/v3/held/{entry_id}/import': () => ({
				imported: 1,
				still_held: 0,
				already_owned: 0,
				discarded: 0
			})
		});

		await renderWithQuery(HeldFileRow, { entry: makeEntry(file), file });

		const slip = page.getByTestId('held-forensic-slip');
		await expect.element(slip).toHaveTextContent('Sharp spectral cliff at 16.1 kHz');
		await expect.element(slip).toHaveTextContent('82% confidence');
		await expect.element(page.getByTestId('spectral-cliff-svg')).toBeVisible();
		expect(
			page.getByTestId('spectral-cliff-svg').element().querySelectorAll('rect').length
		).toBeGreaterThanOrEqual(68);

		await page.getByRole('button', { name: 'Use anyway' }).click();
		const confirmBtn = page.getByRole('dialog').getByRole('button', { name: 'Use anyway' });
		await expect.element(confirmBtn).toBeVisible();
		await confirmBtn.click();
		await expect.poll(() => api.calls('POST /api/v3/held/{entry_id}/import').length).toBe(1);
	});

	it('shows an honest text fallback when spectral_profile is absent instead of a fake ramp', async () => {
		const file = makeFile({ forensic_spectral_profile: null });
		await renderWithQuery(HeldFileRow, { entry: makeEntry(file), file });
		await expect.element(page.getByTestId('spectral-cliff-svg')).not.toBeInTheDocument();
		await expect
			.element(page.getByTestId('held-forensic-slip'))
			.toHaveTextContent(/No 68-band spectral curve/i);
	});

	it('renders the lower_dynamic_range comparison slip and confirms Use anyway before replacing', async () => {
		const file = makeFile({
			id: 12,
			reason: 'lower_dynamic_range',
			reason_text: 'Incoming album is more compressed than your copy.',
			actions: ['use_this_file'],
			forensic_cutoff_hz: null,
			forensic_confidence: null,
			forensic_existing_dr_score: 11.2,
			forensic_dr_score: 5.1
		});
		const api = fakeApi({
			'POST /api/v3/held/{entry_id}/import': () => ({
				imported: 1,
				still_held: 0,
				already_owned: 0,
				discarded: 0
			})
		});

		await renderWithQuery(HeldFileRow, { entry: makeEntry(file), file });

		const slip = page.getByTestId('held-forensic-slip');
		await expect.element(slip).toHaveTextContent('DR11');
		await expect.element(slip).toHaveTextContent('DR5');
		await expect.element(slip).toHaveTextContent('-6 DR');

		await page.getByRole('button', { name: 'Use anyway' }).click();
		const confirmBtn = page.getByRole('dialog').getByRole('button', { name: 'Use anyway' });
		await expect.element(confirmBtn).toBeVisible();
		await confirmBtn.click();

		await expect.poll(() => api.calls('POST /api/v3/held/{entry_id}/import').length).toBe(1);
	});
});
