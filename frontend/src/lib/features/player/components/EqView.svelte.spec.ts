import { page } from 'vitest/browser';
import '../../../../app.css';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { renderWithQuery } from '$lib/test/render';
import { eqStore } from '$lib/features/player/state/eq.svelte';
import { EQ_PRESETS } from '$lib/features/player/state/eqPresets';
import EqView from './EqView.svelte';

function resetEq() {
	eqStore.resetToFlat();
	if (eqStore.enabled) eqStore.toggleEq();
}

beforeEach(() => {
	resetEq();
});

afterEach(() => {
	resetEq();
});

describe('EqView responsive container layout', () => {
	it('renders the zero-overflow horizontal band fader list inside a 320px/390px container and updates gains and presets live', async () => {
		await page.viewport(320, 844);
		await renderWithQuery(EqView, {});

		const enableSwitch = page.getByRole('checkbox', { name: 'Enable equalizer' });
		await enableSwitch.click();
		await expect.element(enableSwitch).toBeChecked();

		// At 320px (< 26rem), all 10 EQ bands render as native horizontal range inputs with zero overflow.
		const sliders = page.getByRole('slider', { name: /Hz$/ }).all();
		expect(sliders).toHaveLength(10);
		const firstSlider = page.getByRole('slider', { name: '31 Hz' });
		await expect.element(firstSlider).toBeVisible();
		expect((firstSlider.element() as HTMLInputElement).tagName).toBe('INPUT');
		expect((firstSlider.element() as HTMLInputElement).type).toBe('range');

		// Zero horizontal overflow at 320px.
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(320);

		// Applying a preset updates both the store and the visible slider values and dB readouts.
		const presetSelect = page.getByRole('combobox', { name: 'Equalizer preset' });
		await presetSelect.selectOptions('Rock');
		expect(eqStore.activePreset).toBe('Rock');
		expect([...eqStore.gains]).toEqual([...EQ_PRESETS.Rock]);
		await expect.element(firstSlider).toHaveValue('5');
		await expect.element(page.getByText('+5.0 dB').first()).toBeVisible();

		// Adjusting a band slider updates eqStore live and switches preset to Custom.
		const input = firstSlider.element() as HTMLInputElement;
		input.value = '3.5';
		input.dispatchEvent(new Event('input', { bubbles: true }));
		await expect.poll(() => eqStore.gains[0]).toBe(3.5);
		expect(eqStore.activePreset).toBeNull();
		await expect.element(page.getByText('+3.5 dB')).toBeVisible();

		// Reset to flat returns all bands to 0.0 dB.
		await page.getByRole('button', { name: 'Reset equalizer to flat' }).click();
		await expect.poll(() => eqStore.activePreset).toBe('Flat');
		await expect.element(firstSlider).toHaveValue('0');

		// Also stays on the horizontal layout with zero overflow at 390px phone viewport.
		await page.viewport(390, 844);
		await expect.element(firstSlider).toBeVisible();
		expect((firstSlider.element() as HTMLInputElement).tagName).toBe('INPUT');
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(390);
	});

	it('renders the 10-band vertical hardware console at desktop SideDrawer width (432px, >= 26rem)', async () => {
		await page.viewport(432, 844);
		await renderWithQuery(EqView, {});

		await page.getByRole('checkbox', { name: 'Enable equalizer' }).click();

		const firstSlider = page.getByRole('slider', { name: '31 Hz' });
		await expect.element(firstSlider).toBeVisible();
		await expect.element(firstSlider).toHaveAttribute('aria-orientation', 'vertical');
		expect(page.getByRole('slider', { name: /Hz$/ }).all()).toHaveLength(10);
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(432);
	});
});
